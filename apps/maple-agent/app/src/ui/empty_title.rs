//! The empty-state title, in the display face, with a one-shot glint.
//!
//! The word settles, then a thin light rakes across it from the top: a
//! bright edge and a soft tail, so the dotted letters catch light without
//! filling in. The first appearance fades in. New Task keeps the ink and
//! only replays the glint. The caller owns the clock, so the title leaving
//! the tree does not start it again. Reduced motion, and a window nobody
//! is looking at, paint the settled title and ask for no frames.

use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, ContentMask, Element, ElementId, GlobalElementId, Hsla, IntoElement, LayoutId,
    Pixels, SharedString, Style, TextAlign, Window, point, px, size,
};

use super::motion;
use super::theme;

/// How long the title takes to reach its resting ink.
const FADE: Duration = Duration::from_millis(64);
/// When the glint starts, just after the title has settled.
const START_MS: f32 = 72.;
/// How long the glint takes to cross the line.
const TRAVEL_MS: f32 = 280.;
/// How much the top of a letter leads its bottom, so the light rakes.
const RAKE_MS: f32 = 22.;
/// The bright edge follows the soft tail by this much.
const SPARK_LAG_MS: f32 = 14.;
const SPARK_MS: f32 = 96.;
const SPARK_PEAK: f32 = 0.24;
const GLOW_MS: f32 = 200.;
const GLOW_PEAK: f32 = 0.32;
/// Peak strength of the tail, under the bright edge.
const GLOW_ALPHA: f32 = 0.42;
/// Horizontal slices, so the rake is a few steps rather than one bar.
const SLICES: usize = 4;
/// Samples along the lit span. Enough to read as a falloff, not a stack of bars.
const BANDS: usize = 8;
/// One band's share of the line: the lit span split evenly, so the bands
/// meet with no gap between them.
const BAND_STEP: f32 = (GLOW_MS - SPARK_LAG_MS) / TRAVEL_MS / BANDS as f32;
/// Steps the glint's strength is shaped at, so a frame shapes the title a
/// few times rather than once per band and slice.
const LEVELS: usize = 32;

/// The empty-state title. `entrance` fades the ink in. A replay passes
/// `false`, so a title that is already on screen does not blank. `started`
/// is the caller's clock; `None` paints the settled title.
pub fn empty_title(
    text: impl Into<SharedString>,
    entrance: bool,
    started: Option<Instant>,
) -> EmptyTitle {
    EmptyTitle {
        text: text.into(),
        entrance,
        started,
    }
}

pub struct EmptyTitle {
    text: SharedString,
    /// Fade the ink in. False once this visit has already shown the title.
    entrance: bool,
    started: Option<Instant>,
}

impl IntoElement for EmptyTitle {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for EmptyTitle {
    type RequestLayoutState = ();
    type PrepaintState = ();

    /// The screen's one title: a fixed id puts it in the accessibility tree.
    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name("empty-title-text".into()))
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn a11y_role(&self) -> Option<gpui::Role> {
        Some(gpui::Role::Heading)
    }

    /// A heading takes its name from its label, at the screen's top level.
    fn write_a11y_info(&self, node: &mut gpui::accesskit::Node) {
        node.set_label(self.text.to_string());
        node.set_level(1);
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        let text = self.text.clone();
        // The measure closure runs after the parent text style has popped.
        let style = window.text_style();
        let rem = window.rem_size();
        let font_size = style.font_size.to_pixels(rem);
        let line_height = style.line_height_in_pixels(rem);
        let layout = window.request_measured_layout(
            Style::default(),
            move |known, available, window, _cx| {
                measure_title(
                    &text,
                    known.width,
                    available.width,
                    &style,
                    font_size,
                    line_height,
                    window,
                )
            },
        );
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.text.is_empty() || bounds.size.width <= px(0.) {
            return;
        }
        let style = window.text_style();
        let rem = window.rem_size();
        let font_size = style.font_size.to_pixels(rem);
        let line_height = style.line_height_in_pixels(rem);
        let text = self.text.clone();
        let ink = style.color;
        let light = theme::is_light();
        let paused = motion::loops_paused(window, cx);
        let elapsed = self.started.map(elapsed_ms);
        let alpha = ink_alpha(self.entrance, elapsed, paused);
        let content = content_width(window, &text, font_size, &style);
        let wrap = wrap_width(
            content,
            Some(bounds.size.width),
            gpui::AvailableSpace::Definite(bounds.size.width),
        );
        let lines = shape_lines(window, &text, font_size, &style, ink, alpha, wrap);
        let mut top = bounds.top();
        for line in &lines {
            let paragraph = Bounds::new(
                point(bounds.left(), top),
                size(bounds.size.width, line.size(line_height).height),
            );
            line.paint(
                paragraph.origin,
                line_height,
                TextAlign::Center,
                Some(paragraph),
                window,
                cx,
            )
            .ok();
            top += paragraph.size.height;
        }
        if !paused && let Some(elapsed) = elapsed.filter(|elapsed| !sheen_finished(*elapsed)) {
            paint_glint(
                window,
                cx,
                bounds,
                &lines,
                &Glint {
                    text: &text,
                    style: &style,
                    font_size,
                    line_height,
                    wrap,
                    elapsed_ms: elapsed,
                    peak: if light { 0.9 } else { 1. },
                    // On a dark ground the letters catch white light. On a
                    // light one white only fades dark ink, so the light is
                    // the brand's coral there (`theme::title_glint`).
                    color: Hsla::from(gpui::rgb(theme::title_glint())),
                },
            );
            window.request_animation_frame();
        }
    }
}

fn measure_title(
    text: &SharedString,
    known: Option<Pixels>,
    available: gpui::AvailableSpace,
    style: &gpui::TextStyle,
    font_size: Pixels,
    line_height: Pixels,
    window: &mut Window,
) -> gpui::Size<Pixels> {
    if text.is_empty() {
        return size(px(0.), line_height);
    }
    let content = content_width(window, text, font_size, style);
    let wrap = wrap_width(content, known, available);
    let lines = shape_lines(window, text, font_size, style, style.color, 1., wrap);
    size(wrap.unwrap_or(content), block_height(&lines, line_height))
}

/// Wrap when the pane is narrower than the unwrapped title. `None` means
/// the line fits. A known width (the laid-out box) wins over indefinite space.
/// Layout snaps the box's edges to device pixels, which can leave it a
/// fraction narrower than the line it measured; that still fits, or paint
/// would wrap the last word out of a one-line box.
pub(crate) fn wrap_width(
    content: Pixels,
    known: Option<Pixels>,
    available: gpui::AvailableSpace,
) -> Option<Pixels> {
    let limit = known.or(match available {
        gpui::AvailableSpace::Definite(width) => Some(width),
        gpui::AvailableSpace::MinContent | gpui::AvailableSpace::MaxContent => None,
    });
    limit.filter(|limit| *limit > px(0.) && *limit + px(1.) < content)
}

fn content_width(
    window: &mut Window,
    text: &SharedString,
    font_size: Pixels,
    style: &gpui::TextStyle,
) -> Pixels {
    let len = text.len();
    window
        .text_system()
        .shape_line(text.clone(), font_size, &[style.to_run(len)], None)
        .width
}

fn shape_lines(
    window: &mut Window,
    text: &SharedString,
    font_size: Pixels,
    style: &gpui::TextStyle,
    color: Hsla,
    alpha: f32,
    wrap: Option<Pixels>,
) -> Vec<gpui::WrappedLine> {
    if alpha <= 0. || text.is_empty() {
        return Vec::new();
    }
    let mut run = style.to_run(text.len());
    run.color = color.opacity(alpha);
    window
        .text_system()
        .shape_text(text.clone(), font_size, &[run], wrap, None)
        .unwrap_or_default()
        .into_iter()
        .collect()
}

fn visual_rows(line: &gpui::WrappedLine) -> usize {
    line.wrap_boundaries().len() + 1
}

fn block_height(lines: &[gpui::WrappedLine], line_height: Pixels) -> Pixels {
    let height = lines
        .iter()
        .fold(px(0.), |total, line| total + line.size(line_height).height);
    if height == px(0.) {
        line_height
    } else {
        height
    }
}

struct Glint<'a> {
    text: &'a SharedString,
    style: &'a gpui::TextStyle,
    font_size: Pixels,
    line_height: Pixels,
    wrap: Option<Pixels>,
    elapsed_ms: f32,
    peak: f32,
    color: Hsla,
}

fn paint_glint(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    lines: &[gpui::WrappedLine],
    glint: &Glint<'_>,
) {
    // The title shaped at each strength this frame uses, shared by every
    // band and slice: a band's strength depends on its place in the lit
    // span, not on its row or slice.
    let mut shaped: Vec<Option<Vec<gpui::WrappedLine>>> = (0..=LEVELS).map(|_| None).collect();
    let mut top = bounds.top();
    for (index, line) in lines.iter().enumerate() {
        let paragraph = Bounds::new(
            point(bounds.left(), top),
            size(bounds.size.width, line.size(glint.line_height).height),
        );
        for row in 0..visual_rows(line) {
            let row_box = Bounds::new(
                point(bounds.left(), top + glint.line_height * row as f32),
                size(bounds.size.width, glint.line_height),
            );
            paint_row_glint(window, cx, paragraph, row_box, index, glint, &mut shaped);
        }
        top += paragraph.size.height;
    }
}

fn paint_row_glint(
    window: &mut Window,
    cx: &mut App,
    paragraph: Bounds<Pixels>,
    row_box: Bounds<Pixels>,
    index: usize,
    glint: &Glint<'_>,
    shaped: &mut [Option<Vec<gpui::WrappedLine>>],
) {
    let width = row_box.size.width;
    let slice_h = row_box.size.height / SLICES as f32;
    let band_w = width * BAND_STEP;
    for slice in 0..SLICES {
        let y = (slice as f32 + 0.5) / SLICES as f32;
        let lead = x_at(glint.elapsed_ms, y, SPARK_LAG_MS);
        let tail = x_at(glint.elapsed_ms, y, GLOW_MS);
        let top = row_box.top() + slice_h * slice as f32;
        for band in 0..BANDS {
            let x = tail + (lead - tail) * (band as f32 + 0.5) / BANDS as f32;
            if !(-0.08..=1.08).contains(&x) {
                continue;
            }
            let alpha = sheen_overlay(x.clamp(0., 1.), y, glint.elapsed_ms) * glint.peak;
            if alpha < 0.04 {
                continue;
            }
            let level = ((alpha * LEVELS as f32).round() as usize).min(LEVELS);
            let center = row_box.left() + width * x;
            let clip = Bounds::new(
                point(center - band_w * 0.5, top),
                size(band_w, slice_h + px(1.)),
            );
            let lines = shaped[level].get_or_insert_with(|| {
                shape_lines(
                    window,
                    glint.text,
                    glint.font_size,
                    glint.style,
                    glint.color,
                    level as f32 / LEVELS as f32,
                    glint.wrap,
                )
            });
            let Some(line) = lines.get(index) else {
                continue;
            };
            window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                line.paint(
                    paragraph.origin,
                    glint.line_height,
                    TextAlign::Center,
                    Some(paragraph),
                    window,
                    cx,
                )
                .ok();
            });
        }
    }
}

/// Where, across the line, a mark `lag_ms` after the glint's arrival sits.
fn x_at(elapsed_ms: f32, y: f32, lag_ms: f32) -> f32 {
    (elapsed_ms - START_MS - y * RAKE_MS - lag_ms) / TRAVEL_MS
}

/// Resting ink, `0` at the start and `1` once the title has settled.
pub(crate) fn title_alpha(elapsed_ms: f32) -> f32 {
    motion::ease_out_cubic((elapsed_ms / FADE.as_millis() as f32).clamp(0., 1.))
}

/// Full ink on a replay, so a title that is already on screen does not
/// blank. The first visit still fades in from transparent. The caller
/// decides which visit this is; a `new_session` before the first paint
/// is still an entrance.
pub(crate) fn ink_alpha(entrance: bool, elapsed_ms: Option<f32>, paused: bool) -> f32 {
    let resting = paused || elapsed_ms.is_none_or(sheen_finished);
    if resting || !entrance {
        1.
    } else {
        title_alpha(elapsed_ms.unwrap_or(0.))
    }
}

/// The light's strength on a point of the title. `x` and `y` run `0..=1` across
/// the line; `y` is 0 at the top. `0` outside the glint.
pub(crate) fn sheen_overlay(x: f32, y: f32, elapsed_ms: f32) -> f32 {
    let arrival = START_MS + x.clamp(0., 1.) * TRAVEL_MS + y.clamp(0., 1.) * RAKE_MS;
    let glow = envelope((elapsed_ms - arrival) / GLOW_MS, GLOW_PEAK) * GLOW_ALPHA;
    let spark = envelope((elapsed_ms - arrival - SPARK_LAG_MS) / SPARK_MS, SPARK_PEAK);
    (glow + spark).clamp(0., 1.)
}

fn envelope(t: f32, peak_at: f32) -> f32 {
    if !(0.0..1.0).contains(&t) || peak_at <= 0. || peak_at >= 1. {
        return 0.;
    }
    if t <= peak_at {
        motion::ease_out_cubic((t / peak_at).clamp(0., 1.))
    } else {
        let u = (t - peak_at) / (1. - peak_at);
        (1. - u).powi(3)
    }
}

fn sheen_finished(elapsed_ms: f32) -> bool {
    let end = START_MS + TRAVEL_MS + RAKE_MS + GLOW_MS;
    elapsed_ms >= end
}

fn elapsed_ms(started: Instant) -> f32 {
    motion::now()
        .saturating_duration_since(started)
        .as_secs_f32()
        * 1000.
}

/// Where one play of the glint is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GlintClock {
    /// Not played yet: the next frame with motion starts it.
    Ready,
    Running(Instant),
    /// Played, ended by a pause, or given up under reduced motion: the
    /// title rests, and leaving a pause does not play it again.
    Done,
}

impl GlintClock {
    /// When the glint on screen started; `None` paints the settled title.
    pub(crate) fn running(self) -> Option<Instant> {
        match self {
            Self::Running(started) => Some(started),
            Self::Ready | Self::Done => None,
        }
    }
}

/// The screen-owned glint clock. `entrance` is chosen when a clock starts
/// and kept until that clock is replaced, so the fade is not one frame.
#[derive(Clone, Copy)]
pub(crate) struct GlintVisit {
    pub clock: GlintClock,
    pub seen: bool,
    pub entrance: bool,
}

impl GlintVisit {
    pub(crate) fn new() -> Self {
        Self {
            clock: GlintClock::Ready,
            seen: false,
            entrance: true,
        }
    }

    /// New Task plays the glint again over the title on screen.
    pub(crate) fn replay(&mut self) {
        self.clock = GlintClock::Ready;
    }
}

/// One frame with the title in the tree. `paused` is a window nobody is
/// looking at or reduced motion; `reduced` is reduced motion alone.
pub(crate) fn step_title(mut visit: GlintVisit, paused: bool, reduced: bool) -> GlintVisit {
    visit.clock = match visit.clock {
        // Given up, so turning motion back on later does not play it over
        // a title that has long settled.
        GlintClock::Ready if reduced => GlintClock::Done,
        // A window nobody is looking at keeps it for when they do.
        GlintClock::Ready if paused => GlintClock::Ready,
        GlintClock::Ready => {
            visit.entrance = !visit.seen;
            GlintClock::Running(motion::now())
        }
        GlintClock::Running(started) if paused || sheen_finished(elapsed_ms(started)) => {
            GlintClock::Done
        }
        clock => clock,
    };
    visit.seen = true;
    visit
}

/// The empty screen went away. The next visit fades in again.
pub(crate) fn end_visit(mut visit: GlintVisit) -> GlintVisit {
    visit.clock = GlintClock::Ready;
    visit.seen = false;
    visit.entrance = true;
    visit
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{InteractiveElement, ParentElement, Styled};

    #[test]
    fn the_title_settles_before_the_glint_and_the_glint_leaves() {
        assert_eq!(title_alpha(0.), 0.);
        assert!(title_alpha(64.) > 0.99);
        assert_eq!(sheen_overlay(0.5, 0.5, 0.), 0.);
        assert_eq!(sheen_overlay(0.5, 0.5, 40.), 0.);
        assert_eq!(sheen_overlay(0., 0., 800.), 0.);
        assert_eq!(sheen_overlay(1., 1., 800.), 0.);
    }

    #[test]
    fn the_glint_is_bright_at_its_head_and_quiet_behind_it() {
        let y = 0.5;
        let arrival = START_MS + 0.4 * TRAVEL_MS + y * RAKE_MS;
        let head = arrival + SPARK_LAG_MS + SPARK_PEAK * SPARK_MS;
        let at_head = sheen_overlay(0.4, y, head);
        let behind = sheen_overlay(0.05, y, head);
        let ahead = sheen_overlay(0.9, y, head);
        assert!(at_head > 0.7, "head {at_head}");
        assert!(behind < 0.2, "tail {behind}");
        assert_eq!(ahead, 0., "ahead of the light should still be dark");
    }

    #[test]
    fn a_narrow_pane_wraps_the_long_title_and_a_wide_one_does_not() {
        // German "Arbeite an allem, was du möchtest…" is the long title.
        // A 320px pane wraps it. The English line fits a 720px hero.
        assert_eq!(
            wrap_width(px(640.), None, gpui::AvailableSpace::Definite(px(320.))),
            Some(px(320.))
        );
        assert_eq!(
            wrap_width(px(292.), None, gpui::AvailableSpace::Definite(px(720.))),
            None
        );
        assert_eq!(
            wrap_width(px(640.), Some(px(280.)), gpui::AvailableSpace::MaxContent),
            Some(px(280.))
        );
        // Layout snaps the box's edges to device pixels, so a centred box
        // can come out up to half a pixel narrower than its line: still one
        // line, not a wrapped last word painted out of the box.
        assert_eq!(
            wrap_width(px(292.4), Some(px(292.)), gpui::AvailableSpace::MaxContent),
            None
        );
    }

    #[test]
    fn the_top_of_a_letter_catches_the_light_before_the_bottom() {
        let x = 0.5;
        let arrival_top = START_MS + x * TRAVEL_MS;
        let caught = arrival_top + SPARK_LAG_MS + SPARK_PEAK * SPARK_MS;
        let top = sheen_overlay(x, 0., caught);
        let bottom = sheen_overlay(x, 1., caught);
        assert!(top > bottom, "top {top} bottom {bottom}");
        assert!(top > 0.7, "top {top}");
    }

    struct TitleProbe {
        text: SharedString,
        width: f32,
        /// Laid out as the empty screen does: centred in a column, at the
        /// width it measures, rather than stretched to the pane.
        centred: bool,
        started: Option<Instant>,
        /// How often the view has drawn, so a test sees the frames it asks for.
        renders: usize,
    }

    impl gpui::Render for TitleProbe {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            self.renders += 1;
            let title = gpui::div()
                .debug_selector(|| "empty-title-bounds".to_string())
                .child(empty_title(self.text.clone(), false, self.started));
            gpui::div()
                .w(px(self.width))
                .font_family(crate::assets::FONT_DISPLAY)
                .text_size(px(36.))
                .line_height(px(48.))
                .child(if self.centred {
                    gpui::div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(title)
                } else {
                    title.w_full()
                })
        }
    }

    fn probe_window(
        cx: &mut gpui::TestAppContext,
        probe: TitleProbe,
    ) -> (gpui::Entity<TitleProbe>, &mut gpui::VisualTestContext) {
        cx.update(|cx| {
            cx.text_system()
                .add_fonts(
                    crate::assets::FONTS
                        .iter()
                        .map(|font| std::borrow::Cow::Borrowed(*font))
                        .collect(),
                )
                .unwrap();
        });
        cx.update(|cx| cx.set_reduce_motion(false));
        let (probe, cx) = cx.add_window_view(|_, _| probe);
        cx.simulate_resize(gpui::size(px(900.), px(700.)));
        // A window nobody is looking at pauses the glint.
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        (probe, cx)
    }

    #[gpui::test]
    fn a_narrow_german_title_keeps_every_wrapped_row(cx: &mut gpui::TestAppContext) {
        let (probe, cx) = probe_window(
            cx,
            TitleProbe {
                text: "Arbeite an allem, was du möchtest…".into(),
                width: 320.,
                centred: false,
                started: None,
                renders: 0,
            },
        );
        let narrow = cx.debug_bounds("empty-title-bounds").expect("title");
        assert!(
            narrow.size.height >= px(96.),
            "styled parent did not wrap the title, got {:?}",
            narrow.size
        );
        probe.update(cx, |probe, cx| {
            probe.text = "Work on anything.".into();
            probe.width = 720.;
            cx.notify();
        });
        let wide = cx.debug_bounds("empty-title-bounds").expect("title");
        assert_eq!(wide.size.height, px(48.), "wide title {:?}", wide.size);
    }

    /// A glint in progress paints over the title, keeps its size and asks
    /// for the next frame; once it has run its course the title asks for none.
    #[gpui::test]
    fn a_running_glint_asks_for_frames_until_it_ends(cx: &mut gpui::TestAppContext) {
        let start = Instant::now();
        motion::set_test_now(Some(start + Duration::from_millis(220)));
        let (probe, cx) = probe_window(
            cx,
            TitleProbe {
                text: "Work on anything.".into(),
                width: 720.,
                centred: true,
                started: Some(start),
                renders: 0,
            },
        );
        let renders =
            |cx: &mut gpui::VisualTestContext| probe.read_with(cx, |probe, _| probe.renders);
        let frame = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| window.simulate_next_frame(app));
            cx.run_until_parked();
        };
        assert_eq!(
            cx.debug_bounds("empty-title-bounds")
                .expect("title")
                .size
                .height,
            px(48.)
        );
        let before = renders(cx);
        frame(cx);
        assert!(
            renders(cx) > before,
            "a running glint asks for the next frame"
        );

        motion::set_test_now(Some(start + Duration::from_secs(2)));
        frame(cx);
        let settled = renders(cx);
        frame(cx);
        frame(cx);
        motion::set_test_now(None);
        assert_eq!(renders(cx), settled, "a settled title asks for no frames");
    }

    #[test]
    fn the_glints_bands_meet_with_no_gap() {
        // Neighbouring bands sit one step apart across the lit span, and
        // each is one step wide.
        let lead = x_at(300., 0.5, SPARK_LAG_MS);
        let tail = x_at(300., 0.5, GLOW_MS);
        let step = (lead - tail) / BANDS as f32;
        assert!(
            (step - BAND_STEP).abs() < 1e-6,
            "step {step} band {BAND_STEP}"
        );
    }

    #[test]
    fn a_pause_ends_a_running_glint_and_leaving_it_does_not_replay() {
        let start = Instant::now();
        motion::set_test_now(Some(start));
        let running = step_title(GlintVisit::new(), false, false);
        assert_eq!(running.clock, GlintClock::Running(start));
        let paused = step_title(running, true, false);
        assert_eq!(paused.clock, GlintClock::Done);
        assert_eq!(step_title(paused, false, false).clock, GlintClock::Done);

        // A glint that has run its course rests too.
        motion::set_test_now(Some(start + Duration::from_millis(600)));
        assert_eq!(step_title(running, false, false).clock, GlintClock::Done);
        motion::set_test_now(None);
    }

    /// A window nobody is looking at keeps the glint for when they do.
    /// Reduced motion gives it up, so turning motion on later does not play
    /// it over a title that settled long ago.
    #[test]
    fn an_unplayed_glint_waits_for_a_window_but_not_for_reduced_motion() {
        let start = Instant::now();
        motion::set_test_now(Some(start));
        let hidden = step_title(GlintVisit::new(), true, false);
        assert_eq!(hidden.clock, GlintClock::Ready);
        let looked = step_title(hidden, false, false);
        assert_eq!(looked.clock, GlintClock::Running(start));
        assert!(!looked.entrance, "the title was already on screen");

        let reduced = step_title(GlintVisit::new(), true, true);
        assert_eq!(reduced.clock, GlintClock::Done);
        assert_eq!(step_title(reduced, false, false).clock, GlintClock::Done);
        motion::set_test_now(None);
    }

    #[test]
    fn a_replay_keeps_the_ink_and_a_remount_does_not_restart_the_clock() {
        assert_eq!(ink_alpha(true, Some(0.), false), 0.);
        assert_eq!(ink_alpha(false, Some(0.), false), 1.);
        assert_eq!(ink_alpha(true, None, true), 1.);
        let start = Instant::now();
        motion::set_test_now(Some(start));
        let first = step_title(GlintVisit::new(), false, false);
        motion::set_test_now(Some(start + Duration::from_millis(30)));
        assert_eq!(
            step_title(first, false, false).clock,
            GlintClock::Running(start),
            "a later frame keeps the clock"
        );
        motion::set_test_now(None);
    }

    #[test]
    fn an_entrance_fade_lasts_past_the_frame_that_started_it() {
        motion::set_test_now(Some(Instant::now()));
        let first = step_title(GlintVisit::new(), false, false);
        assert!(first.entrance);
        let second = step_title(first, false, false);
        assert!(second.entrance, "the next frame must keep the fade");
        assert_eq!(second.clock, first.clock);
        assert!(ink_alpha(second.entrance, Some(16.), false) < 0.99);

        let mut replay = second;
        replay.replay();
        let replay = step_title(replay, false, false);
        assert!(!replay.entrance);
        assert_eq!(ink_alpha(replay.entrance, Some(0.), false), 1.);
        assert!(!step_title(replay, false, false).entrance);

        let boot = end_visit(replay);
        let shown = step_title(boot, false, false);
        assert!(
            shown.entrance,
            "bootstrap before the first paint still fades"
        );
        assert!(step_title(shown, false, false).entrance);
        motion::set_test_now(None);
    }
}
