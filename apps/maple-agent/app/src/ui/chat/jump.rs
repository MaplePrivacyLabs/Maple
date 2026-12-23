//! Controls that float over the transcript.
//!
//! At the top edge, a date chip says when the messages in view were sent
//! while the reader scrolls back, and that older history is loading. At
//! the bottom edge, the jump button takes them back to the latest message.
//! When something happens below while they read, it opens into a chip that
//! says what, then settles back to a round button that still shows it: the
//! breathing dot while Maple works, a count of replies, the alert after a
//! failed run.
//!
//! Each floating control is one element that eases in on
//! [`motion::FLOAT`] and out on [`motion::FLOAT_OUT`], and keeps drawing
//! while it leaves, so turning back mid-way carries on from where it is
//! drawn.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Context, Div, FontWeight, Hsla, IntoElement, Pixels, SharedString, Window, div,
    prelude::*, px, rems,
};
use maple_agent::agent::{AgentLiveRowIdentity, AgentTimelineItem};

use super::ChatScreen;
use super::transcript::month_key;
use crate::ui::i18n::tr;
use crate::ui::icons::{icon, spinner_with_id};
use crate::ui::morph_text::morph_text;
use crate::ui::motion::{self, HoverBg as _, Tween};
use crate::ui::theme;

/// The round button's side, border included.
const BUTTON: Pixels = px(34.);
/// The count badge's height, and its smallest width.
const BADGE: Pixels = px(17.);
/// How far the badge sits outside the round button's top right corner.
const BADGE_OUT: Pixels = px(5.);
/// Inset of the open chip's lead (the badge, or a mark) from its left end:
/// the border plus padding concentric with the pill's round end.
const LEAD_COUNTED: Pixels = px(8.);
const LEAD_MARK: Pixels = px(10.);
const MARK: Pixels = px(13.);
const GAP: Pixels = px(6.);
const PAD_END: Pixels = px(13.);
/// How long the chip stays open on its own: passive news, then news that
/// went wrong, a beat longer to read.
const HOLD: Duration = Duration::from_millis(2600);
const HOLD_LOUD: Duration = Duration::from_millis(3400);
/// A pointer passing over the button does not open it...
const HOVER_INTENT: Duration = Duration::from_millis(60);
/// ...and slipping off its edge does not snap it shut.
const HOVER_GRACE: Duration = Duration::from_millis(220);
/// How long the date chip stays after the reader stops scrolling back, and
/// after they start reading down again.
const DATE_LINGER: Duration = Duration::from_millis(1200);
const DATE_LEAVE: Duration = Duration::from_millis(400);
/// A jump glides at most this share of the viewport: a longer one lands
/// that far short of the end at once, so a jump from the start of a long
/// task costs no more than a short one and draws no rows on the way.
const GLIDE_REACH: f32 = 0.6;

/// What the jump button says, ranked like the sidebar's `TaskActivity::of`:
/// a run in progress, then how the last run ended, then replies they have
/// not seen. A question or permission request is not among them: its card
/// stays above the composer, in view wherever the reader is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Jump {
    Latest,
    /// The latest page is reloading in place of a glide; a click waits.
    Loading,
    Working,
    /// Replies that arrived below; `running` while Maple still works.
    New {
        count: usize,
        running: bool,
    },
    Failed,
}

impl Jump {
    pub(super) fn of(running: bool, failed: bool, unseen: usize) -> Self {
        if running {
            return if unseen > 0 {
                Self::New {
                    count: unseen,
                    running: true,
                }
            } else {
                Self::Working
            };
        }
        if failed {
            Self::Failed
        } else if unseen > 0 {
            Self::New {
                count: unseen,
                running: false,
            }
        } else {
            Self::Latest
        }
    }

    /// Went wrong: this keeps the chip open longer.
    fn loud(self) -> bool {
        self == Self::Failed
    }

    fn count(self) -> Option<usize> {
        match self {
            Self::New { count, .. } => Some(count),
            _ => None,
        }
    }

    /// The same news in other words: a count that changed, or a run that
    /// ended with the replies still unread, is not news.
    fn same_news(self, other: Self) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }
}

/// When the chip opens on its own. New replies announce once: after the
/// chip has said "new messages" and settled, more replies only tick its
/// count, until the reader has read to the end. "Maple is working" is said
/// once per run, however often the reader scrolls up during it. What went
/// wrong announces every time it turns up.
#[derive(Debug, Default)]
pub(super) struct Announcer {
    announced: bool,
    last: Option<Jump>,
    /// The run "Maple is working" was said for.
    working_run: Option<String>,
}

impl Announcer {
    /// Whether "Maple is working" was last said for `run`.
    fn working_for(&self, run: Option<&str>) -> bool {
        self.working_run.as_deref() == run
    }

    /// Whether `jump` opens the chip; `run` is the run in progress.
    pub(super) fn update(&mut self, jump: Jump, run: Option<&str>) -> bool {
        let previous = self.last.replace(jump);
        let announce = match jump {
            Jump::Latest => false,
            Jump::New { .. } => !std::mem::replace(&mut self.announced, true),
            // Latched on the first sight, even when the chip is already
            // open under the pointer.
            Jump::Working => {
                let said = run.is_some() && self.working_run.as_deref() == run;
                self.working_run = run.map(str::to_owned);
                !said
            }
            _ => previous.is_none_or(|previous| !previous.same_news(jump)),
        };
        // Nothing unread is left to have announced.
        if matches!(jump, Jump::Latest | Jump::Working) {
            self.announced = false;
        }
        announce
    }

    /// The reader caught up: what is unread starts over, but the run in
    /// progress has still been announced.
    pub(super) fn reset(&mut self) {
        *self = Self {
            working_run: self.working_run.take(),
            ..Self::default()
        };
    }
}

/// A glide to the end of the thread.
#[derive(Clone, Copy, Debug)]
pub(super) struct Glide {
    from: Pixels,
    started: Instant,
    token: motion::Token,
    /// Where it last put the list, in pixels and as the row on top.
    /// Anything else moving the list (keys, the scrollbar) moves that row;
    /// rows above measuring as they lay out only move the pixels.
    at: Pixels,
    top: gpui::ListOffset,
}

/// When `created_ms` was, on this computer's clock.
fn local_time(created_ms: u128) -> chrono::DateTime<chrono::Local> {
    chrono::DateTime::<chrono::Local>::from(
        std::time::UNIX_EPOCH + std::time::Duration::from_millis(created_ms as u64),
    )
}

/// How the date chip and the thread's start name a day.
#[derive(Debug, PartialEq, Eq)]
enum DayName {
    Today,
    Yesterday,
    Date { month: u32, day: u32 },
}

impl DayName {
    fn of(sent: chrono::NaiveDate, today: chrono::NaiveDate) -> Self {
        if sent == today {
            Self::Today
        } else if today.pred_opt() == Some(sent) {
            Self::Yesterday
        } else {
            Self::Date {
                month: chrono::Datelike::month(&sent),
                day: chrono::Datelike::day(&sent),
            }
        }
    }
}

/// A row's day words, with the row's time, the day and the language they
/// were built for.
type LastLabel = std::cell::RefCell<
    Option<(
        u128,
        chrono::NaiveDate,
        unic_langid::LanguageIdentifier,
        SharedString,
    )>,
>;

/// `build`'s words for the row sent at `created_ms`, kept while the row,
/// the day and the language stay: the date chip and the thread's start
/// read them on every frame they show.
fn last_label(
    last: &LastLabel,
    created_ms: u128,
    build: impl FnOnce(chrono::NaiveDate) -> SharedString,
) -> SharedString {
    let today = chrono::Local::now().date_naive();
    let locale = crate::ui::i18n::current_locale();
    if let Some((at, day, language, words)) = &*last.borrow()
        && *at == created_ms
        && *day == today
        && *language == locale
    {
        return words.clone();
    }
    let words = build(today);
    *last.borrow_mut() = Some((created_ms, today, locale, words.clone()));
    words
}

/// What the jump button says, kept while its news and the language stay.
#[derive(Clone)]
struct JumpText {
    jump: Jump,
    locale: unic_langid::LanguageIdentifier,
    words: SharedString,
    label: SharedString,
    count: SharedString,
}

/// A reply from Maple, rather than the reader's message or a step.
fn is_reply(item: &AgentTimelineItem) -> bool {
    item.item_type == "message" && item.role.as_deref() != Some("user")
}

/// A reply with text to read: a reply starts empty when it streams, and
/// a run that fails before it says anything leaves one empty.
fn shows_reply(item: &AgentTimelineItem) -> bool {
    is_reply(item)
        && item
            .text
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
}

/// A reply on screen with no text yet: its first text is what counts.
pub(super) fn reply_without_text(item: &AgentTimelineItem) -> bool {
    is_reply(item) && !shows_reply(item)
}

/// Everything the floating controls remember between frames.
pub(super) struct Floating {
    /// Replies that arrived while the reader was scrolled up.
    pub(super) unseen: usize,
    /// The replies `unseen` counts, so that each counts once across its
    /// streamed chunks and its save: by the live identity those share, or
    /// by id when it has none.
    counted_live: HashSet<AgentLiveRowIdentity>,
    counted_ids: HashSet<String>,
    /// The page generation a reply was counted below the loaded rows in:
    /// until the latest page loads again, the window's bottom is not the
    /// thread's end.
    below: Option<u64>,
    /// The last run failed while they were scrolled up.
    pub(super) failed: bool,
    announcer: Announcer,
    jump: Option<Jump>,
    open: bool,
    /// The pointer is over the button, or the keyboard is on it: either
    /// holds the chip open.
    hovered: bool,
    focused: bool,
    focus: Option<gpui::FocusHandle>,
    /// The open chip's measured words and badge, kept while they read the
    /// same: (words, count, rem size) and their widths.
    widths: Option<(SharedString, SharedString, Pixels, Pixels, Pixels)>,
    text: Option<JumpText>,
    /// The date chip's and the thread start's last words.
    date_text: LastLabel,
    start_text: LastLabel,
    close_task: Option<gpui::Task<()>>,
    hover_task: Option<gpui::Task<()>>,
    shown: motion::Float,
    opened: Tween,
    width: Tween,
    badge_in_chip: Tween,
    badge_shown: Tween,
    fail: Tween,
    tick: Option<Instant>,
    ping: Option<Instant>,
    pub(super) glide: Option<Glide>,
    date_until: Option<Instant>,
    date_task: Option<gpui::Task<()>>,
    date_shown: motion::Float,
    /// Where the list's top was when it last laid out, which the next
    /// frame compares with where it is (`read_scroll`); `None` once rows
    /// were rebuilt under it, until it lays out again.
    laid_out_top: Rc<Cell<Option<Pixels>>>,
    /// How far the reader has moved the list up since they last moved it
    /// down, so that a slow scroll back adds up across frames.
    climbed: Pixels,
}

impl Default for Floating {
    fn default() -> Self {
        Self {
            unseen: 0,
            counted_live: HashSet::new(),
            counted_ids: HashSet::new(),
            below: None,
            failed: false,
            announcer: Announcer::default(),
            jump: None,
            open: false,
            hovered: false,
            focused: false,
            focus: None,
            widths: None,
            text: None,
            date_text: LastLabel::default(),
            start_text: LastLabel::default(),
            close_task: None,
            hover_task: None,
            shown: motion::Float::default(),
            opened: Tween::new(0.),
            width: Tween::pixels(BUTTON.as_f32()),
            badge_in_chip: Tween::new(0.),
            badge_shown: Tween::new(0.),
            fail: Tween::new(0.),
            tick: None,
            ping: None,
            glide: None,
            date_until: None,
            date_task: None,
            date_shown: motion::Float::default(),
            laid_out_top: Rc::default(),
            climbed: px(0.),
        }
    }
}

impl Floating {
    /// Another task opened, or a new one: nothing shown carries over, and
    /// dropping the old timers cancels them.
    pub(super) fn reset(&mut self) {
        let focus = self.focus.take();
        *self = Self::default();
        self.focus = focus;
    }

    fn held(&self) -> bool {
        self.hovered || self.focused
    }

    /// A row arrived live below where the reader is: replies count once
    /// they show text, each once however many chunks it streams in.
    pub(super) fn note_arrival(&mut self, item: &AgentTimelineItem) {
        if shows_reply(item) && self.account_for(item) {
            self.unseen += 1;
        }
    }

    /// A reply arrived below the rows loaded (older history is open, in
    /// page `generation`): it counts, and stays counted at the window's
    /// bottom until the latest page loads.
    pub(super) fn note_below(&mut self, item: &AgentTimelineItem, generation: u64) {
        if shows_reply(item) {
            self.below = Some(generation);
            self.note_arrival(item);
        }
    }

    /// A row left the bottom of the window for older history: a reply with
    /// text was read or counted there, so its later chunks or its save are
    /// not new. One still empty was neither: its first text counts.
    pub(super) fn note_left_below(&mut self, item: &AgentTimelineItem) {
        if shows_reply(item) {
            self.account_for(item);
        }
    }

    /// The date chip's last words, while they are today's and in the
    /// current language.
    fn last_date(&self) -> Option<SharedString> {
        let today = chrono::Local::now().date_naive();
        let locale = crate::ui::i18n::current_locale();
        self.date_text
            .borrow()
            .as_ref()
            .filter(|(_, day, language, _)| *day == today && *language == locale)
            .map(|(_, _, _, words)| words.clone())
    }

    /// Whether a reply counted below the rows loaded in page `generation`
    /// is still out of the window.
    pub(super) fn counted_below(&self, generation: u64) -> bool {
        self.below == Some(generation)
    }

    /// Records a reply as accounted for: by the live identity its chunks
    /// and save share, and by its id, which a save shares with the stored
    /// copy history loads. Either one already known is the same reply.
    /// Whether it was new.
    fn account_for(&mut self, item: &AgentTimelineItem) -> bool {
        // Looked up before it is copied: a reply's every chunk comes here.
        let live_new = item
            .live
            .as_ref()
            .is_some_and(|live| !self.counted_live.contains(live));
        let id_new = !self.counted_ids.contains(&item.id);
        if live_new && let Some(live) = &item.live {
            self.counted_live.insert(live.clone());
        }
        if id_new {
            self.counted_ids.insert(item.id.clone());
        }
        id_new && (live_new || item.live.is_none())
    }

    /// The selected task's run ended. Only the latest outcome shows: a
    /// failure while the reader is up the thread, cleared by any later end.
    pub(super) fn run_finished(&mut self, failed: bool, following: bool) {
        self.failed = failed && !following;
    }

    /// The jump button is open into a chip.
    #[cfg(test)]
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    /// The jump button's focus, once it has drawn.
    #[cfg(test)]
    pub(super) fn focus(&self) -> Option<gpui::FocusHandle> {
        self.focus.clone()
    }

    /// Rows were rebuilt under the list, which moved its top without the
    /// reader: nothing is compared until it lays out again.
    pub(super) fn forget_scroll(&mut self) {
        self.laid_out_top.set(None);
        self.climbed = px(0.);
    }

    /// The list has laid out since its rows were last rebuilt, measuring
    /// the rows around its top.
    pub(super) fn laid_out(&self) -> bool {
        self.laid_out_top.get().is_some()
    }

    /// The reader is back at the end: everything below has been seen.
    fn caught_up(&mut self) {
        self.unseen = 0;
        self.counted_live.clear();
        self.counted_ids.clear();
        self.below = None;
        self.failed = false;
        self.announcer.reset();
    }
}

/// Width of `text` in the window's font at `size` and `weight`.
fn text_width(window: &Window, text: &SharedString, size: Pixels, weight: FontWeight) -> Pixels {
    let mut style = window.text_style();
    style.font_size = size.into();
    style.font_weight = weight;
    let run = style.to_run(text.len());
    window
        .text_system()
        .shape_line(text.clone(), size, &[run], None)
        .width
}

fn hsla(color: u32) -> Hsla {
    gpui::rgb(color).into()
}

/// Progress through `duration` since `at`, or `None` once it has passed.
fn since(at: Option<Instant>, duration: Duration, now: Instant) -> Option<f32> {
    let elapsed = now.saturating_duration_since(at?);
    (elapsed < duration).then(|| elapsed.as_secs_f32() / duration.as_secs_f32())
}

/// One state's mark, cross-fading with the others in one `size` box.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    Arrow,
    Running,
    Fail,
    Loading,
}

/// The element ids of one mark's layers: arrow, running, fail, loading,
/// the running dot's loop and the loading spinner's.
type MarkIds = [&'static str; 6];
const COMPACT_IDS: MarkIds = [
    "jump-compact-arrow",
    "jump-compact-running",
    "jump-compact-fail",
    "jump-compact-loading",
    "jump-compact-breath",
    "jump-compact-spinner",
];
const LEAD_IDS: MarkIds = [
    "jump-lead-arrow",
    "jump-lead-running",
    "jump-lead-fail",
    "jump-lead-loading",
    "jump-lead-breath",
    "jump-lead-spinner",
];

fn mark(ids: MarkIds, state: Mark, size: Pixels) -> Div {
    let layer = |id: &'static str, this: Mark| {
        let glyph = move || -> AnyElement {
            match this {
                Mark::Arrow => icon("arrow-down", size, theme::text_secondary()).into_any_element(),
                Mark::Fail => icon("circle-alert", size, theme::status_error()).into_any_element(),
                Mark::Loading => {
                    spinner_with_id(SharedString::new_static(ids[5]), size, theme::text_muted())
                }
                Mark::Running => motion::ticker(
                    SharedString::new_static(ids[4]),
                    motion::RUNNING_BREATH,
                    |phase| {
                        let grey = gpui::rgb(theme::sidebar_running());
                        // Phase 0 is the full dot, so a paused loop rests on it.
                        let breath = motion::pulse(phase, 0.25, 0., 1.);
                        div()
                            .size(px(8.))
                            .rounded_full()
                            .bg(grey.alpha(0.5 + 0.5 * breath))
                            .shadow(vec![
                                gpui::BoxShadow::new(
                                    px(0.),
                                    px(0.),
                                    grey.alpha(0.3 * breath).into(),
                                )
                                .blur_radius(px(4.)),
                            ])
                            .into_any_element()
                    },
                )
                .into_any_element(),
            }
        };
        motion::animated(
            SharedString::new_static(id),
            if state == this { 1. } else { 0. },
            motion::TOGGLE,
            move |shown| {
                if shown <= 0. {
                    return div().into_any_element();
                }
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(shown)
                    .child(glyph())
                    .into_any_element()
            },
        )
    };
    div()
        .relative()
        .flex_none()
        .size(size)
        .child(layer(ids[0], Mark::Arrow))
        .child(layer(ids[1], Mark::Running))
        .child(layer(ids[2], Mark::Fail))
        .child(layer(ids[3], Mark::Loading))
}

impl ChatScreen {
    /// The reader is at the thread's end, so has read what arrived below.
    /// The bottom of a window whose newer rows were dropped is not: replies
    /// counted while scrolled up may be among them. Nor, until the latest
    /// page loads, is the stored end of one that counted replies arriving
    /// below it, which paging forward does not bring.
    pub(super) fn at_thread_end(&self) -> bool {
        self.list_state.is_following_tail()
            && !self.pages.after
            && !self.floating.counted_below(self.pages.generation)
    }

    /// What the jump button says now.
    pub(super) fn jump_state(&self) -> Jump {
        if self.reload_pending {
            return Jump::Loading;
        }
        Jump::of(
            self.is_run_active(),
            self.floating.failed,
            self.floating.unseen,
        )
    }

    /// When the row at `ix` was sent. A row the app adds itself (a failed
    /// send's error) has no time, so it takes the nearest row's before it,
    /// or else after it, looking a few rows each way.
    pub(super) fn sent_ms(&self, ix: usize) -> Option<u128> {
        const NEAR: usize = 8;
        let sent = |item: &AgentTimelineItem| (item.created_ms > 0).then_some(item.created_ms);
        let mut before = self.timeline.get(..=ix)?.iter().rev().take(NEAR);
        before.find_map(sent).or_else(|| {
            self.timeline
                .get(ix + 1..)?
                .iter()
                .take(NEAR)
                .find_map(sent)
        })
    }

    /// The thread's top edge, once nothing older is left to load: when the
    /// task began.
    pub(super) fn thread_start_label(&self) -> Option<SharedString> {
        if self.pages.before {
            return None;
        }
        self.sent_ms(0).map(|sent| self.start_label(sent))
    }

    /// What the date chip says while the reader scrolls back: the task's
    /// start at the very top, otherwise when the message on top was sent.
    pub(super) fn date_chip_label(&self) -> Option<SharedString> {
        let top = self.list_state.logical_scroll_top();
        let ix = top.item_ix.min(self.timeline.len().checked_sub(1)?);
        let first =
            top.item_ix == 0 && -self.list_state.scroll_px_offset_for_scrollbar().y < px(60.);
        if first && let Some(start) = self.thread_start_label() {
            return Some(start);
        }
        // Deep in a long run of rows with no time (failed sends), the day
        // last shown stays; with none shown yet there is no day to tell.
        match self.sent_ms(ix) {
            Some(sent) => Some(self.date_label(sent)),
            None => self.floating.last_date(),
        }
    }

    /// "Start of task" with the day the task's first message was sent.
    /// Built once per row and day, like the hover timestamp.
    pub(super) fn start_label(&self, created_ms: u128) -> SharedString {
        last_label(&self.floating.start_text, created_ms, |today| {
            self.messages.computed(
                "chat-history-start",
                &format!("{created_ms}:{today}"),
                || {
                    let day = self.day_label(created_ms);
                    self.messages
                        .get("chat-history-start", [("date", day.to_string().into())])
                },
            )
        })
    }

    /// The date chip's words for a row: its day and time, as in
    /// `Today · 14:05` or `Nov 21 · 09:30`. Built once per row and day.
    pub(super) fn date_label(&self, created_ms: u128) -> SharedString {
        last_label(&self.floating.date_text, created_ms, |today| {
            self.messages
                .computed("chat-date", &format!("{created_ms}:{today}"), || {
                    let sent = local_time(created_ms);
                    self.messages.get(
                        "chat-date",
                        [
                            ("day", self.day_label(created_ms).to_string().into()),
                            ("time", sent.format("%H:%M").to_string().into()),
                        ],
                    )
                })
        })
    }

    /// The day a row was sent: Today, Yesterday or the month and day.
    fn day_label(&self, created_ms: u128) -> SharedString {
        let sent = local_time(created_ms).date_naive();
        let today = chrono::Local::now().date_naive();
        match DayName::of(sent, today) {
            DayName::Today => tr("chat-day-today"),
            DayName::Yesterday => tr("chat-day-yesterday"),
            DayName::Date { month, day } => self.messages.get(
                "settings-usage-short-date",
                [
                    ("month", tr(month_key(month)).to_string().into()),
                    ("day", day.into()),
                ],
            ),
        }
    }

    /// For the box around the list, once the list in it has laid out:
    /// notes where the list's top is then, for the next frame's
    /// `read_scroll`.
    pub(super) fn note_list_laid_out(
        &self,
    ) -> impl Fn(Vec<gpui::Bounds<Pixels>>, &mut Window, &mut gpui::App) + 'static {
        let list = self.list_state.clone();
        let laid_out_top = self.floating.laid_out_top.clone();
        move |_, _, _| laid_out_top.set(Some(-list.scroll_px_offset_for_scrollbar().y))
    }

    /// Scrolling back brings the date chip; reading down again sends it off
    /// soon after. Called once a frame before the list lays out.
    ///
    /// Whatever moved the list since it last laid out is the reader: the
    /// wheel, the scrollbar, keys. The list moves itself only while laying
    /// out (rows measuring above the top), and rows rebuilt under it leave
    /// nothing to compare (`forget_scroll`). The jump button's glide moves
    /// it too, down to the end, which says nothing about where the reader is
    /// reading.
    pub(super) fn read_scroll(&mut self, cx: &mut Context<Self>) {
        let Some(last) = self.floating.laid_out_top.get() else {
            return;
        };
        if self.floating.glide.is_some() {
            self.floating.climbed = px(0.);
            return;
        }
        let top = -self.list_state.scroll_px_offset_for_scrollbar().y;
        let now = motion::now();
        // A slow scroll moves a pixel or less a frame: it adds up.
        if top < last {
            self.floating.climbed += last - top;
        } else if top > last {
            self.floating.climbed = px(0.);
        }
        if top < last && self.floating.climbed > px(2.) && !self.list_state.is_following_tail() {
            self.floating.date_until = Some(now + DATE_LINGER);
            self.schedule_date_hide(DATE_LINGER, cx);
        } else if top > last + px(6.)
            && self
                .floating
                .date_until
                .is_some_and(|until| until > now + DATE_LEAVE)
        {
            self.floating.date_until = Some(now + DATE_LEAVE);
            self.schedule_date_hide(DATE_LEAVE, cx);
        }
    }

    /// One pending hide: a newer one replaces it, and dropping the old
    /// task cancels it.
    fn schedule_date_hide(&mut self, after: Duration, cx: &mut Context<Self>) {
        self.floating.date_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            this.update(cx, |_, cx| cx.notify()).ok();
        }));
    }

    fn schedule_jump_close(&mut self, after: Duration, cx: &mut Context<Self>) {
        self.floating.close_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            this.update(cx, |this, cx| {
                if !this.floating.held() {
                    this.floating.open = false;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Hovering the button, or reaching it with the keyboard, peeks at what
    /// it says; leaving closes it again after a beat, since the reader has
    /// now seen it.
    fn jump_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.floating.hovered = hovered;
        self.peek_changed(cx);
    }

    fn peek_changed(&mut self, cx: &mut Context<Self>) {
        self.floating.hover_task = None;
        if !self.floating.held() {
            if self.floating.open {
                self.schedule_jump_close(HOVER_GRACE, cx);
            }
            return;
        }
        // Holding it holds an open chip open.
        self.floating.close_task = None;
        if self.floating.open || matches!(self.floating.jump, None | Some(Jump::Latest)) {
            return;
        }
        // The keyboard means it at once; a passing pointer may not.
        let intent = if cx.reduce_motion() || self.floating.focused {
            Duration::ZERO
        } else {
            HOVER_INTENT
        };
        self.floating.hover_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(intent).await;
            this.update(cx, |this, cx| {
                if this.floating.held() {
                    this.floating.open = true;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    pub(super) fn jump_clicked(&mut self, cx: &mut Context<Self>) {
        // A reload of the latest page is already on its way.
        if self.reload_pending {
            return;
        }
        // The button leaves from under the keyboard: the composer takes the
        // keys back.
        if self.floating.focused {
            self.screen_focus_pending = true;
        }
        self.go_to_latest(cx);
        cx.notify();
    }

    /// To the end of the thread: a glide, or a reload of the latest page
    /// when the window is behind it (a newer page, or live activity it
    /// missed).
    fn go_to_latest(&mut self, cx: &mut Context<Self>) {
        if self.window_behind() {
            self.reload_paged_latest(cx);
        } else {
            self.start_glide(cx);
        }
    }

    /// The rows loaded stop short of the thread's end: a newer page, or
    /// live activity the window missed.
    fn window_behind(&self) -> bool {
        self.pages.after
            || self.pages.has_missed_live()
            || (self.pages.snapshot_partial && !self.is_run_active())
    }

    /// Glide to the end: only the last stretch moves (see `GLIDE_REACH`),
    /// in a time that grows with the distance, re-reading the end every
    /// frame so rows that arrive or finish measuring move the landing.
    pub(super) fn start_glide(&mut self, cx: &mut Context<Self>) {
        let max = self.list_state.max_offset_for_scrollbar().y;
        let top = (-self.list_state.scroll_px_offset_for_scrollbar().y)
            .max(px(0.))
            .min(max);
        let distance = max - top;
        if cx.reduce_motion() || distance < px(2.) {
            self.list_state.scroll_to_end();
            return;
        }
        let reach = self.list_state.viewport_bounds().size.height * GLIDE_REACH;
        let from = if distance > reach {
            let from = max - reach;
            self.list_state
                .set_offset_from_scrollbar(gpui::point(px(0.), -from));
            from
        } else {
            top
        };
        self.floating.glide = Some(Glide {
            from,
            started: motion::now(),
            token: motion::glide(max - from),
            at: from,
            top: self.list_state.logical_scroll_top(),
        });
    }

    /// The rows were rebuilt around the one on top (`rebuild_window`),
    /// which may now sit at another index: the glide reads it as its own.
    pub(super) fn reanchor_glide(&mut self) {
        let top = self.list_state.logical_scroll_top();
        if let Some(glide) = &mut self.floating.glide {
            glide.top = top;
        }
    }

    /// Any wheel, press or key on the transcript takes over from a glide.
    pub(super) fn cancel_glide(&mut self) {
        self.floating.glide = None;
    }

    /// Advance a glide; called once a frame before the list lays out.
    pub(super) fn step_glide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(glide) = self.floating.glide else {
            return;
        };
        // Something else moved the list since the last frame, or holds its
        // scrollbar: it leads.
        if self.list_state.is_scrollbar_dragging()
            || (self.list_state.logical_scroll_top() != glide.top
                && !self.list_state.is_following_tail())
        {
            self.cancel_glide();
            return;
        }
        let now = motion::now();
        let progress = motion::progress(glide.started, glide.token, now, cx.reduce_motion());
        // At the end already: the rows below measured shorter than their
        // estimate, or the last step reached it.
        if progress >= 1. || self.list_state.is_following_tail() {
            self.floating.glide = None;
            // Older rows arriving on the way pushed newer ones out: this
            // end is not the thread's, so the latest page reloads instead.
            if self.window_behind() {
                self.go_to_latest(cx);
                return;
            }
            self.list_state.scroll_to_end();
            return;
        }
        // Rows above the top measured as they laid out: the same rows are
        // on screen at another offset, so the glide carries on from there.
        let top = -self.list_state.scroll_px_offset_for_scrollbar().y;
        let from = glide.from + (top - glide.at);
        let end = self.list_state.max_offset_for_scrollbar().y;
        let at = from + (end - from) * (glide.token.easing)(progress);
        self.list_state
            .set_offset_from_scrollbar(gpui::point(px(0.), -at));
        if let Some(glide) = &mut self.floating.glide {
            glide.from = from;
            glide.at = at;
            glide.top = self.list_state.logical_scroll_top();
        }
        window.request_animation_frame();
    }

    /// The date chip over the transcript's top edge: while the reader
    /// scrolls back, when the message at the top was sent; while older
    /// history loads, that it is loading.
    pub(super) fn render_date_chip(
        &mut self,
        following: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let now = motion::now();
        let reduced = cx.reduce_motion();
        let loading = self.pages.loading && self.pages.loading_older;
        let want = !following
            && !self.timeline.is_empty()
            && (loading || self.floating.date_until.is_some_and(|until| until > now));
        if !want && self.floating.date_until.is_some_and(|until| until <= now) {
            self.floating.date_until = None;
        }
        let (shown, drift, moving) = self.floating.date_shown.step(want, now, reduced);
        if moving {
            window.request_animation_frame();
        }
        if shown <= 0. && !want {
            return None;
        }
        let label = if loading {
            tr("chat-history-loading")
        } else {
            self.date_chip_label()?
        };
        let chip = div()
            .id("date-chip-body")
            .flex()
            .items_center()
            .gap(GAP)
            .px(px(10.))
            .py(px(3.))
            .rounded_full()
            .bg(gpui::rgb(theme::bg_elevated()))
            .border_1()
            .border_color(gpui::rgb(theme::border()))
            .shadow_md()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(gpui::rgb(theme::text_secondary()))
            .when(want, |chip| chip.block_mouse_except_scroll())
            .role(gpui::Role::Status)
            .when(loading, |chip| {
                chip.child(spinner_with_id(
                    "date-chip-spinner".into(),
                    px(12.),
                    theme::text_muted(),
                ))
            })
            .child(gpui::text!(label));
        Some(
            div()
                .absolute()
                .top(px(10.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .debug_selector(|| "date-chip".into())
                .child(motion::floating(chip, shown, drift, -1.))
                .into_any_element(),
        )
    }

    /// The jump button over the transcript's bottom edge (see the module
    /// docs). `show`: the reader is scrolled up, or the window missed live
    /// activity it must reload, and no glide is under way.
    pub(super) fn render_jump(
        &mut self,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let now = motion::now();
        let reduced = cx.reduce_motion();
        // At the end everything below has been read, whether the button
        // is still fading or already gone (a long glide outlasts it).
        if self.at_thread_end() {
            self.floating.caught_up();
        }
        // The button leaving from under the keyboard (a wheel to the end, a
        // jump) hands the keys back to the composer.
        if !show
            && self
                .floating
                .focus
                .as_ref()
                .is_some_and(|focus| focus.is_focused(window))
        {
            self.screen_focus_pending = true;
            window.request_animation_frame();
        }
        let (shown, drift, moving) = self.floating.shown.step(show, now, reduced);
        if moving {
            window.request_animation_frame();
        }
        if !show && shown <= 0. {
            // Gone: rest as the plain round button, so it comes back from
            // a known shape. What it announced stays said until the reader
            // reaches the end (`caught_up`): a glide that outlasts the
            // fade and is cancelled does not announce the same news again.
            let floating = &mut self.floating;
            // A button that leaves from under the pointer or the keyboard
            // gets no hover or blur event for it.
            floating.hovered = false;
            floating.focused = false;
            if floating.jump.take().is_some() {
                floating.open = false;
                floating.opened = Tween::new(0.);
                floating.width = Tween::pixels(BUTTON.as_f32());
                floating.badge_in_chip = Tween::new(0.);
                floating.badge_shown = Tween::new(0.);
                floating.close_task = None;
            }
            return None;
        }
        if show {
            let jump = self.jump_state();
            let previous = self.floating.jump.replace(jump);
            // A run that ends as the next begins, in one batch of events,
            // stays Working: the new run is still news.
            let next_run =
                jump == Jump::Working && !self.floating.announcer.working_for(self.active_run());
            if previous != Some(jump) || next_run {
                self.jump_changed(previous, jump, cx);
            }
        }
        let jump = self.floating.jump.unwrap_or(Jump::Latest);
        let counted = jump.count().is_some();
        // The keyboard on the button peeks like the pointer does.
        let focus = self
            .floating
            .focus
            .get_or_insert_with(|| cx.focus_handle().tab_stop(true).tab_index(0))
            .clone();
        let focused = show && focus.is_focused(window);
        if focused != self.floating.focused {
            self.floating.focused = focused;
            self.peek_changed(cx);
        }
        let JumpText {
            words,
            label,
            count,
            ..
        } = self.jump_text(jump);
        let rem = window.rem_size();
        let (word_width, badge_width) = match &self.floating.widths {
            Some((cached_words, cached_count, cached_rem, word_width, badge_width))
                if *cached_words == words && *cached_count == count && *cached_rem == rem =>
            {
                (*word_width, *badge_width)
            }
            _ => {
                let word_width = text_width(
                    window,
                    &words,
                    rems(0.75).to_pixels(rem),
                    FontWeight::MEDIUM,
                );
                let badge_width = if counted {
                    (text_width(window, &count, px(11.), FontWeight::BOLD) + px(8.)).max(BADGE)
                } else {
                    BADGE
                };
                self.floating.widths =
                    Some((words.clone(), count.clone(), rem, word_width, badge_width));
                (word_width, badge_width)
            }
        };
        let lead = if counted {
            LEAD_COUNTED + badge_width
        } else {
            LEAD_MARK + MARK
        };
        let open_width = lead + GAP + word_width + PAD_END + px(2.);
        let floating = &mut self.floating;
        let open = floating.open && jump != Jump::Latest;
        let step = |tween: &mut Tween, to: f32, token, window: &mut Window| {
            let (value, moving) = tween.step(to, token, now, reduced);
            if moving {
                window.request_animation_frame();
            }
            value
        };
        let opened = step(
            &mut floating.opened,
            if open { 1. } else { 0. },
            motion::FLOAT,
            window,
        );
        let target_width = open_width.as_f32().ceil();
        let open_w = step(&mut floating.width, target_width, motion::FLOAT, window);
        let width = BUTTON + (px(open_w) - BUTTON) * opened;
        let in_chip = step(
            &mut floating.badge_in_chip,
            if open && counted { 1. } else { 0. },
            motion::FLOAT,
            window,
        );
        let badge_wanted = counted;
        let badge_token = if badge_wanted {
            motion::FLOAT
        } else {
            motion::FLOAT_OUT
        };
        let badge_shown = step(
            &mut floating.badge_shown,
            if badge_wanted { 1. } else { 0. },
            badge_token,
            window,
        );
        let fail = step(
            &mut floating.fail,
            if jump == Jump::Failed { 1. } else { 0. },
            motion::TOGGLE,
            window,
        );
        // The count brightens when it changes, and the button gives one soft
        // halo when it turns red.
        let tick = since(floating.tick, motion::ATTENTION.duration, now).filter(|_| !reduced);
        let ping = since(floating.ping, motion::ATTENTION.duration, now).filter(|_| !reduced);
        if tick.is_some() || ping.is_some() {
            window.request_animation_frame();
        }
        // Settling: the words go first, then the width closes and the
        // round button's mark comes back. Opening runs the other way.
        let words_shown = ((opened - 0.5) / 0.5).clamp(0., 1.);
        let mark_shown = 1. - (opened / 0.5).clamp(0., 1.);
        let compact = match jump {
            Jump::Failed => Mark::Fail,
            Jump::Loading => Mark::Loading,
            Jump::Working | Jump::New { running: true, .. } => Mark::Running,
            Jump::Latest | Jump::New { running: false, .. } => Mark::Arrow,
        };
        let lead_mark = if compact == Mark::Arrow && !counted {
            Mark::Arrow
        } else {
            compact
        };
        let edge = motion::mix(
            hsla(theme::border()),
            hsla(theme::status_error()).opacity(0.5),
            fail,
        );
        let elevated = hsla(theme::bg_elevated());
        let hover = motion::mix(elevated, hsla(theme::bg_sidebar_pill()), 0.5);
        let mut shadows = vec![
            gpui::BoxShadow::new(px(0.), px(4.), gpui::hsla(0., 0., 0., 0.25))
                .blur_radius(px(6.))
                .spread_radius(px(-1.)),
            gpui::BoxShadow::new(px(0.), px(2.), gpui::hsla(0., 0., 0., 0.2))
                .blur_radius(px(4.))
                .spread_radius(px(-2.)),
        ];
        if let Some(ping) = ping {
            let eased = (motion::ATTENTION.easing)(ping);
            shadows.push(
                gpui::BoxShadow::new(
                    px(0.),
                    px(0.),
                    hsla(theme::status_error()).opacity(0.32 * (1. - eased)),
                )
                .spread_radius(px(8.) * eased),
            );
        }
        let mut word_text = morph_text("jump-words", words.clone());
        if matches!(jump, Jump::Working | Jump::New { running: true, .. }) && !theme::is_light() {
            word_text = word_text
                .shine(
                    motion::RUNNING_SHINE,
                    gpui::rgb(theme::sidebar_running_shine()),
                )
                .shine_band(0.55, 0.3);
        }
        let island = div()
            .id("jump-to-latest")
            .debug_selector(|| "jump-to-latest".into())
            .role(gpui::Role::Button)
            .aria_label(label)
            .key_context("Button")
            .track_focus(&focus)
            .focus_visible(crate::ui::widgets::focus_ring)
            .on_key_down(ChatScreen::sidebar_button_key_down)
            .relative()
            .flex_none()
            .h(BUTTON)
            .w(width)
            .rounded_full()
            .overflow_hidden()
            .border_1()
            .border_color(edge)
            .shadow(shadows)
            .cursor_pointer()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(gpui::rgb(theme::text_primary()))
            // Shown, it takes the pointer from the row under it (the wheel
            // still scrolls the thread); leaving, it lets it through.
            // The plain arrow never opens, so the pointer gets its words.
            .when(show && jump == Jump::Latest, |island| {
                island.tooltip(crate::ui::widgets::tooltip(words.clone(), None))
            })
            .when(show, |island| {
                island
                    .block_mouse_except_scroll()
                    .on_click(cx.listener(|this, _, _, cx| this.jump_clicked(cx)))
                    .on_hover(
                        cx.listener(|this, hovered: &bool, _, cx| this.jump_hovered(*hovered, cx)),
                    )
            })
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .size(BUTTON - px(2.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(mark_shown)
                    .child(mark(COMPACT_IDS, compact, px(16.))),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .gap(GAP)
                    .pl(if counted {
                        LEAD_COUNTED - px(1.)
                    } else {
                        LEAD_MARK - px(1.)
                    })
                    .whitespace_nowrap()
                    .opacity(words_shown)
                    .child(if counted {
                        // The badge rides over this space.
                        div().flex_none().w(badge_width).h(BADGE)
                    } else {
                        mark(LEAD_IDS, lead_mark, MARK)
                    })
                    .child(word_text),
            )
            .bg(elevated)
            .hover_bg(hover);
        // One badge in two places: the round button's corner, cut out of
        // its edge by a ring in the window's ground, and the open chip's
        // lead, where the ring fades since it crosses no edge there.
        let corner = gpui::point(BUTTON + BADGE_OUT - badge_width, -BADGE_OUT);
        let lead_at = gpui::point(LEAD_COUNTED, (BUTTON - BADGE) / 2.);
        let badge_at = gpui::point(
            corner.x + (lead_at.x - corner.x) * in_chip,
            corner.y + (lead_at.y - corner.y) * in_chip,
        );
        let badge_fill = motion::mix(
            hsla(theme::text_primary()),
            hsla(theme::sidebar_running_shine()),
            tick.map_or(0., |tick| 1. - (motion::ATTENTION.easing)(tick)),
        );
        let badge = div()
            .absolute()
            .left(badge_at.x)
            .top(badge_at.y)
            .h(BADGE)
            .min_w(BADGE)
            .px(px(4.))
            .rounded(BADGE / 2.)
            .flex()
            .items_center()
            .justify_center()
            .bg(badge_fill)
            .shadow(vec![
                gpui::BoxShadow::new(px(0.), px(0.), hsla(theme::bg_app()).opacity(1. - in_chip))
                    .spread_radius(px(2.)),
            ])
            .opacity(badge_shown)
            .text_size(px(11.))
            .line_height(BADGE)
            .font_weight(FontWeight::BOLD)
            .child(morph_text("jump-count", count).color(gpui::rgb(theme::bg_app())));
        Some(
            div()
                .absolute()
                .bottom_3()
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(motion::floating(
                    div()
                        .relative()
                        .w(width)
                        .h(BUTTON)
                        .child(island)
                        .when(badge_shown > 0., |wrap| wrap.child(badge)),
                    shown,
                    drift,
                    1.,
                ))
                .into_any_element(),
        )
    }

    /// What the button says for `jump`, built when it changes rather than
    /// every frame.
    fn jump_text(&mut self, jump: Jump) -> JumpText {
        let locale = crate::ui::i18n::current_locale();
        if let Some(text) = &self.floating.text
            && text.jump == jump
            && text.locale == locale
        {
            return text.clone();
        }
        let n = jump.count().unwrap_or(0);
        // Words: the open chip's lead says the count, so they drop it.
        let words: SharedString = match jump {
            Jump::Latest => tr("chat-jump-latest"),
            Jump::Loading => tr("chat-history-loading"),
            Jump::Working => tr("chat-turn-working"),
            Jump::New { .. } => {
                crate::ui::i18n::tr_args("chat-jump-new", [("count", (n as i64).into())])
            }
            Jump::Failed => tr("chat-task-failed"),
        };
        // Said as what the button does, then what it found.
        let status: SharedString = match jump {
            Jump::New { .. } => {
                crate::ui::i18n::tr_args("chat-jump-new-label", [("count", (n as i64).into())])
            }
            _ => words.clone(),
        };
        // Loading, it has nowhere to jump yet: it says only that.
        let label: SharedString = match jump {
            Jump::Latest | Jump::Loading => words.clone(),
            _ => {
                crate::ui::i18n::tr_args("chat-jump-label", [("status", status.to_string().into())])
            }
        };
        let count: SharedString = match jump.count() {
            Some(count) if count > 99 => "99+".into(),
            Some(count) => count.to_string().into(),
            None => "".into(),
        };
        let text = JumpText {
            jump,
            locale,
            words,
            label,
            count,
        };
        self.floating.text = Some(text.clone());
        text
    }

    /// The selected task's run in progress.
    fn active_run(&self) -> Option<&str> {
        self.selected_session
            .as_ref()
            .and_then(|session| self.active_runs.get(session))
            .map(String::as_str)
    }

    /// The button's news changed: open it to say so, or tick its count.
    fn jump_changed(&mut self, previous: Option<Jump>, jump: Jump, cx: &mut Context<Self>) {
        let now = motion::now();
        let run = self
            .selected_session
            .as_ref()
            .and_then(|session| self.active_runs.get(session))
            .map(String::as_str);
        let announce = self.floating.announcer.update(jump, run);
        if let (Some(before), Some(after)) = (previous.and_then(Jump::count), jump.count())
            && before != after
        {
            self.floating.tick = Some(now);
        }
        let turned_loud = jump.loud() && previous.is_none_or(|previous| !previous.same_news(jump));
        if turned_loud && previous.is_some() {
            self.floating.ping = Some(now);
        }
        if jump == Jump::Latest {
            self.floating.open = false;
        } else if announce {
            self.floating.open = true;
            if !self.floating.held() {
                self.schedule_jump_close(if jump.loud() { HOLD_LOUD } else { HOLD }, cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_replies_announce_once_and_then_only_count() {
        let mut announcer = Announcer::default();
        let new = |count| Jump::New {
            count,
            running: false,
        };
        assert!(!announcer.update(Jump::Latest, None));
        assert!(announcer.update(new(1), None), "the first reply announces");
        assert!(
            !announcer.update(new(2), None),
            "a second reply only ticks the count"
        );
        assert!(!announcer.update(new(12), None));
        // The run ending with replies still unread is not news either.
        assert!(!announcer.update(
            Jump::New {
                count: 12,
                running: true
            },
            Some("r1")
        ));
        // A failure is different news.
        assert!(announcer.update(Jump::Failed, None));
        assert!(
            !announcer.update(new(13), None),
            "back to replies, already announced"
        );
    }

    #[test]
    fn the_announcement_rearms_once_nothing_is_unread() {
        let mut announcer = Announcer::default();
        let new = Jump::New {
            count: 1,
            running: true,
        };
        assert!(announcer.update(Jump::Working, Some("r1")));
        assert!(announcer.update(new, Some("r1")));
        // Read to the end: the next reply announces again.
        announcer.reset();
        assert!(announcer.update(new, Some("r1")));
        // The next run starting with nothing unread re-arms it too.
        assert!(announcer.update(Jump::Working, Some("r2")));
        assert!(announcer.update(new, Some("r2")));
    }

    #[test]
    fn days_are_named_from_today() {
        let day = |y, m, d| chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap();
        let today = day(2026, 3, 1);
        assert_eq!(DayName::of(today, today), DayName::Today);
        assert_eq!(DayName::of(day(2026, 2, 28), today), DayName::Yesterday);
        assert_eq!(
            DayName::of(day(2026, 2, 27), today),
            DayName::Date { month: 2, day: 27 }
        );
        assert_eq!(
            DayName::of(day(2025, 3, 1), today),
            DayName::Date { month: 3, day: 1 },
            "a year back is a date, not today"
        );
    }

    #[test]
    fn maple_working_is_said_once_per_run() {
        let mut announcer = Announcer::default();
        assert!(announcer.update(Jump::Working, Some("r1")));
        // The latest page reloading in the same run, then back to working:
        // unsaid.
        assert!(announcer.update(Jump::Loading, Some("r1")));
        assert!(!announcer.update(Jump::Working, Some("r1")));
        // Scrolling to the end and back up during the run says nothing new.
        announcer.reset();
        assert!(!announcer.update(Jump::Working, Some("r1")));
        // The run ends; the next one is news.
        assert!(!announcer.update(Jump::Latest, None));
        assert!(announcer.update(Jump::Working, Some("r2")));
    }

    #[test]
    fn the_button_ranks_like_the_sidebar() {
        assert_eq!(
            Jump::of(true, true, 3),
            Jump::New {
                count: 3,
                running: true
            }
        );
        assert_eq!(Jump::of(true, false, 0), Jump::Working);
        assert_eq!(Jump::of(false, true, 3), Jump::Failed);
        assert_eq!(
            Jump::of(false, false, 2),
            Jump::New {
                count: 2,
                running: false
            }
        );
        assert_eq!(Jump::of(false, false, 0), Jump::Latest);
    }

    fn row(id: &str, item_type: &str, role: Option<&str>) -> AgentTimelineItem {
        AgentTimelineItem {
            label: None,
            persisted: None,
            live: None,
            truncated: None,
            revision: 0,
            id: id.to_string(),
            call_id: None,
            item_type: item_type.to_string(),
            role: role.map(str::to_string),
            title: None,
            text: Some(format!("{id} says")),
            status: None,
            input: None,
            output: None,
            created_ms: 0,
            merge: "replace".to_string(),
        }
    }

    #[test]
    fn only_replies_count_and_the_last_run_marks_a_failure() {
        let mut floating = Floating::default();
        floating.note_arrival(&row("r1", "message", Some("assistant")));
        floating.note_arrival(&row("u1", "message", Some("user")));
        floating.note_arrival(&row("t1", "tool", None));
        floating.note_arrival(&row("e1", "error", None));
        assert_eq!(floating.unseen, 1);
        // The same reply again, as its next chunk, is not another.
        floating.note_arrival(&row("r1", "message", Some("assistant")));
        assert_eq!(floating.unseen, 1);
        // Nor is one with no text yet.
        let mut empty = row("r2", "message", Some("assistant"));
        empty.text = Some(" ".to_string());
        floating.note_arrival(&empty);
        assert_eq!(floating.unseen, 1);
        assert!(!floating.failed, "an error row is not a failed run");
        floating.run_finished(true, false);
        assert!(floating.failed);
        // A later run that ends well replaces it.
        floating.run_finished(false, false);
        assert!(!floating.failed);
        // A failure read at the end is already seen.
        floating.run_finished(true, true);
        assert!(!floating.failed);
        floating.run_finished(true, false);
        floating.caught_up();
        assert_eq!(floating.unseen, 0);
        assert!(!floating.failed);
    }

    /// A reply read as its stored copy, which carries no live identity,
    /// is not new when its save arrives below with that key and its live
    /// identity, nor when its live chunks do.
    #[test]
    fn a_save_of_a_reply_read_as_its_stored_copy_is_not_new() {
        let live = AgentLiveRowIdentity {
            run_id: "run".to_string(),
            occurrence: 1,
        };
        let mut floating = Floating::default();
        // Read in the window, then pushed out by older history.
        floating.note_left_below(&row("stored:t:1:5", "message", Some("assistant")));
        let mut saved = row("stored:t:1:5", "message", Some("assistant"));
        saved.live = Some(live.clone());
        floating.note_below(&saved, 0);
        assert_eq!(floating.unseen, 0, "its save is the reply already read");
        let mut chunk = row("live:run:1", "message", Some("assistant"));
        chunk.live = Some(live);
        floating.note_below(&chunk, 0);
        assert_eq!(floating.unseen, 0, "and so is a late chunk of it");
        // Another reply below still counts.
        floating.note_below(&row("stored:t:1:6", "message", Some("assistant")), 0);
        assert_eq!(floating.unseen, 1);
    }
}
