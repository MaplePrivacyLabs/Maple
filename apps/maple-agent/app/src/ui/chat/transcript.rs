//! The transcript list and the row renderers behind it. Rows read the
//! shared `TranscriptCtx` caches; nothing here parses or derives on a
//! frame.

use crate::ui::motion::HoverBg as _;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{Bounds, Div, Entity, IntoElement, Pixels, SharedString, Window, div, prelude::*, px};
use maple_agent::agent::{
    ActivityRefusal, ActivityRefusalKind, AgentPermissionReason, AgentTimelineItem,
    EXTERNAL_AGENT_ACTIVITY_KEY, ExternalAgentActivity, ExternalAgentRef, USAGE_LIMIT_MESSAGE,
};

use super::cache::{MAX_DIFF_LINES, MarkdownKind};
use super::changes;
use super::speech::speak_message_button;
use super::step::{self, StepState};
use super::turn::{self, TurnRow};
use super::{CONTENT_WIDTH, ChatScreen, QuestionSelection, TranscriptCtx};

use crate::ui::i18n::{MessageCache, tr};
use crate::ui::icons::{icon, spinner};
use crate::ui::markdown;
use crate::ui::motion;
use crate::ui::rich_text::{self, RenderCtx};
use crate::ui::text_input::TextInput;
use crate::ui::theme;
use crate::ui::typography;
use crate::ui::widgets;

impl ChatScreen {
    pub(super) fn render_transcript(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        // The list follows its own tail: it snaps to the end on each
        // layout until the user scrolls up, and re-engages when the view
        // returns to the bottom. Every mutation goes through splice or
        // remeasure, so the count only drifts if a code path forgot to.
        let count = self.timeline.len();
        if self.list_state.item_count() != count {
            self.list_state
                .reset_with_uniform_height(count, super::TRANSCRIPT_ROW_ESTIMATE);
        }
        let following = self.list_state.is_following_tail();
        // Load just before the reader reaches the top, however they got
        // there (wheel, scrollbar, keys), or when the loaded rows all fit
        // and cannot scroll to ask. Once per visit, so a failure does not
        // retry on every frame.
        let laid_out = self.list_state.viewport_bounds().size.height > px(0.);
        let near_top = laid_out
            && (self.list_state.max_offset_for_scrollbar().y <= px(0.)
                || (!following && self.list_state.logical_scroll_top().item_ix < 5));
        if !near_top {
            self.pages.top_load = None;
        } else if self.pages.before
            && !self.pages.loading
            && !self.list_state.is_scrollbar_dragging()
            && count > 0
            && self.pages.top_load != Some(count)
        {
            self.pages.top_load = Some(count);
            self.load_history_page(true, cx);
        }
        // Entrances read one clock for the whole frame and ask for the next
        // frame only while one is still running.
        let now = motion::now();
        let reduced = cx.reduce_motion();
        // Where loops hold still, a running turn's line rests too.
        let still = motion::loops_paused(window, cx);
        if self.row_motion.settle(now, reduced) {
            window.request_animation_frame();
        }
        let switch_reveal = self.row_motion.switch_progress(now, reduced);
        let show_jump = self.pages.has_missed_live()
            || (self.pages.snapshot_partial && !self.is_run_active())
            || (count > 0 && !following);
        let tool_details = self.tool_details;
        // The call a permission request on screen is about.
        let waiting_step = self.waiting_step();
        let entity = cx.entity().downgrade();
        // A link to a file of the task opens that file; others open the
        // browser. Bound to the task on screen now, so a click that lands
        // after a switch does nothing.
        let open_link = self.selected_session.clone().map(|task| {
            let target = entity.clone();
            let generation = self.pages.generation;
            Rc::new(move |link: String, _: &mut Window, cx: &mut gpui::App| {
                if let Some(chat) = target.upgrade() {
                    chat.update(cx, |chat, cx| {
                        chat.open_task_link(&task, generation, link, cx);
                    });
                }
            }) as rich_text::LinkHandler
        });
        let selection = self.selection.clone();
        let transcript_focus = self.transcript_focus.clone();
        // Rows note when they paint in view, so a wheel elsewhere in the
        // pane can report the rows on screen like the list's own wheel.
        self.painted_rows.set(None);
        let painted_rows = self.painted_rows.clone();
        // Only the visible items (plus a small overdraw) are built each
        // frame; the list measures and caches the rest. Everything else is
        // read through the entity so nothing is cloned per frame.
        let list = gpui::list(self.list_state.clone(), move |ix, window, cx| {
            let Some(chat_entity) = entity.upgrade() else {
                return div().into_any_element();
            };
            let chat = chat_entity.read(cx);
            let Some(item) = chat.timeline.get(ix) else {
                return div().into_any_element();
            };
            // Each activity chunk has a disclosure; only the first also
            // carries the overall turn's animated status line.
            let turn = chat.turns.row(ix);
            let lead = turn.lead(ix);
            let open = lead.is_none_or(|lead| chat.chunk_open(lead));
            if !open && matches!(turn, TurnRow::Step(_)) {
                return div().into_any_element();
            }
            // A row that arrived live enters, timed from view state so
            // scrolling it away and back never replays the entrance.
            let entrance = chat.row_motion.entrance(&item.id, now, reduced);
            let body = open.then(|| {
                let render_ctx = RenderCtx {
                    selection: selection.clone(),
                    base_ordinal: Some(chat.markdown_cache.ordinal_for(&item.id)),
                    focus: transcript_focus.clone(),
                    id_seed: item.id.clone(),
                    view: Some(window.current_view()),
                    on_link: open_link.clone(),
                };
                let transcript = TranscriptCtx {
                    messages: &chat.messages,
                    local_error_text: &chat.local_error_text,
                    markdown_cache: &chat.markdown_cache,
                    derived: &chat.derived,
                    attachment_images: &chat.attachment_images,
                    drawn_pictures: &chat.drawn_pictures,
                    attachment_dimensions: &chat.attachment_dimensions,
                    attachment_previews: &chat.attachment_previews,
                    attachment_failures: &chat.attachment_failures,
                    chat: &entity,
                    tool_summaries: &chat.tool_summaries,
                    render: &render_ctx,
                    speech: chat.speech.as_ref(),
                    speech_available: chat.audio_caps.speech,
                    rewind_rows: &chat.rewindable_rows,
                    rewind_available: chat.rewind_available(),
                    position: (ix + 1, chat.timeline.len()),
                    reveal: chat.row_motion.disclosure(&item.id, now, reduced),
                    // Steps of one turn that sit next to each other share
                    // the rail; a reply between two of them breaks it.
                    rail: (
                        matches!(turn, TurnRow::Step(_))
                            && ix > 0
                            && chat.turns.row(ix - 1) != TurnRow::Plain,
                        turn != TurnRow::Plain
                            && matches!(chat.turns.row(ix + 1), TurnRow::Step(_)),
                    ),
                    asked: chat.step_asked(ix, waiting_step),
                    changes: chat.changes_under(ix).map(|(lead, changes)| {
                        let lead = chat.timeline[lead].id.as_str();
                        changes::ReplyChanges {
                            changes,
                            lead,
                            open: chat.open_changes.get(lead),
                        }
                    }),
                };
                let expanded = tool_details != chat.toggled_tools.contains(&item.id);
                let revision = chat
                    .timeline_index
                    .get(&item.id)
                    .map_or(0, |(_, revision)| *revision);
                let mut row =
                    div().child(render_timeline_item(item, revision, expanded, &transcript));
                if item.truncated.is_some() {
                    let id = item.id.clone();
                    let target = entity.clone();
                    row = row.child(
                        widgets::secondary_button(SharedString::from(format!(
                            "expand-{}",
                            item.id
                        )))
                        .text_xs()
                        .mt_2()
                        .child(gpui::text!(tr("chat-full-output")))
                        .on_click(move |_, _, cx| {
                            if let Some(chat) = target.upgrade() {
                                chat.update(cx, |chat, cx| chat.expand_paged_row(&id, cx));
                            }
                        }),
                    );
                }
                // Each chunk keeps the existing details reveal timing.
                let shown = lead.map_or(1., |lead| {
                    chat.row_motion
                        .chunk_disclosure(&chat.timeline[lead].id, now, reduced)
                });
                row.when(shown < 1., |row| row.opacity(motion::ease_out_quint(shown)))
            });
            let body = if let Some(chunk) = chat.turns.chunk(ix) {
                let range = ix..chat.turns.end(ix);
                let outcome = if waiting_step.is_some_and(|index| {
                    range.contains(&index)
                        && chat.step_asked(index, waiting_step) == Some(step::Asked::Waiting)
                }) {
                    Some(step::StepState::Waiting)
                } else if range.into_iter().any(|step| {
                    step::state(
                        chat.timeline[step].status.as_deref(),
                        chat.step_asked(step, waiting_step),
                    ) == step::StepState::Denied
                }) {
                    Some(step::StepState::Denied)
                } else {
                    None
                };
                Some(
                    div()
                        .child(turn::render_chunk(
                            &item.id,
                            chunk,
                            open,
                            chat.turn_runs(ix),
                            outcome,
                            &entity,
                            &chat.messages,
                        ))
                        .children(body),
                )
            } else {
                body
            };
            let line = (turn == TurnRow::Lead)
                .then(|| turn::render_line(chat.turn_line(ix, still), &item.id, &chat.messages));
            let select = |row: Div| {
                if !chat.application_vim_enabled {
                    return row;
                }
                let application_selected = chat.application_vim_selects_timeline(&item.id);
                let application_item_id = item.id.clone();
                let application_entity = entity.clone();
                div()
                    .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| {
                        // A focusable control inside the row owns this
                        // press; keep its keyboard focus.
                        if window.default_prevented() {
                            return;
                        }
                        let Some(chat_entity) = application_entity.upgrade() else {
                            return;
                        };
                        chat_entity.update(cx, |chat, cx| {
                            chat.select_timeline_from_pointer(&application_item_id, window, cx);
                        });
                    })
                    .when(application_selected, |row| {
                        row.rounded(theme::RADIUS_SM)
                            .border_l_2()
                            .border_color(gpui::rgb(theme::accent_ink()))
                    })
                    .child(row)
            };
            let track = |row: Div| track_row(row, ix, &painted_rows);
            let enter =
                |row: Div, entrance| enter_row(row, entrance, &item.id, &chat.row_motion.heights);
            let Some(line) = line else {
                return enter(track(select(body.unwrap_or_else(div))), entrance);
            };
            match entrance {
                // The line stood in the slot under the transcript until
                // this row arrived. It keeps its place, and only what is
                // under it opens.
                Some(Entrance {
                    progress,
                    grow: Some(grow),
                    natural,
                }) if grow.from >= WAITING_ROW_HEIGHT => {
                    let under = Entrance {
                        progress,
                        grow: Some(Grow {
                            from: grow.from - WAITING_ROW_HEIGHT,
                            ..grow
                        }),
                        natural,
                    };
                    let body = body.map(|body| enter(body, Some(under)));
                    track(select(div().child(line).children(body))).into_any_element()
                }
                entrance => enter(track(select(div().child(line).children(body))), entrance),
            }
        })
        .size_full();
        div()
            .id("transcript")
            .role(gpui::Role::Log)
            .aria_label(tr("chat-conversation"))
            .key_context("Transcript")
            .when_some(self.transcript_focus.clone(), |div, focus| {
                div.track_focus(&focus)
            })
            .relative()
            .flex_1()
            .flex()
            .flex_col()
            .min_h_0()
            .capture_any_mouse_down(cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                if event.button == gpui::MouseButton::Right
                    && let Some(selection) = &this.selection
                {
                    selection.update(cx, |selection, _| selection.clear_context_link());
                }
            }))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    if let Some(focus) = &this.transcript_focus {
                        window.focus(focus, cx);
                    }
                    this.popup
                        .open(super::ChatPopup::Transcript(event.position), cx);
                }),
            )
            .children(self.render_transcript_menu(window, cx))
            .child(
                // The list element does not apply padding itself, so the
                // gutter lives here. Same column width as the composer. On a
                // wide window the width never changes, so a resize keeps
                // every measured row; the pane scrolls the list from the
                // margins (`scroll_transcript_from_pane`).
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .max_w(CONTENT_WIDTH)
                    .mx_auto()
                    .px_6()
                    // While a turn's line waits under the list, the
                    // padding sits under the line instead (see
                    // `render_under_transcript`).
                    .when(!self.line_in_slot(), |rows| rows.pb_4())
                    // Another task's transcript fades in when it lands.
                    .when(switch_reveal < 1., |rows| {
                        rows.opacity(motion::ease_out_quint(switch_reveal))
                    })
                    .child(
                        // The list's own wheel scrolls it; the pane's must
                        // not scroll it a second time.
                        div()
                            .size_full()
                            .on_scroll(|_, _, cx| cx.stop_propagation())
                            .child(list),
                    ),
            )
            .child(crate::ui::scrollbar::scrollbar(
                "transcript-scrollbar",
                self.list_state.clone(),
            ))
            .when(self.pages.after, |container| {
                container.child(
                    under_transcript_column().child(
                        widgets::secondary_button("history-newer")
                            .my_1()
                            .text_xs()
                            .child(gpui::text!(tr("chat-history-newer")))
                            .on_click(
                                cx.listener(|chat, _, _, cx| chat.load_history_page(false, cx)),
                            ),
                    ),
                )
            })
            .when(show_jump, |container| {
                container.child(self.render_jump_to_latest(cx))
            })
            .when_some(self.runtime_error.clone(), |container, error| {
                container.child(
                    under_transcript_column()
                        .child(widgets::banner(widgets::Tone::Error, error).mb_2()),
                )
            })
            .children(
                self.render_notice(cx)
                    .map(|notice| under_transcript_column().child(notice.mb_2())),
            )
    }

    /// A wheel anywhere in the chat pane that nothing under the pointer
    /// takes for itself: the margins and gutters, the banners, the
    /// message being sent, the space beside the composer. It scrolls the
    /// transcript the way the list's own wheel does: the same 20 px
    /// line, letting go of the tail on the way up and taking it again at
    /// the bottom, and the rows on screen reported for paging and images.
    pub(super) fn scroll_transcript_from_pane(
        &mut self,
        event: &gpui::ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta = event.delta.pixel_delta(px(20.)).y;
        if delta == px(0.) {
            return;
        }
        // Distances from the top. A list sent to its end holds a scroll
        // top past the last row until its next layout; that reads as more
        // than the range, so clamp to it.
        let range = self.list_state.max_offset_for_scrollbar().y;
        let top = (-self.list_state.scroll_px_offset_for_scrollbar().y)
            .max(px(0.))
            .min(range);
        let target = (top - delta).max(px(0.)).min(range);
        // At either end the wheel has nothing to move; leaving the list
        // alone keeps a short transcript following its tail.
        if target != top {
            self.list_state
                .set_offset_from_scrollbar(gpui::point(px(0.), -target));
            cx.notify();
        }
        // The list's own wheel reports the rows it last painted, also at
        // the end where its scroll top names no row; report the same.
        if let Some((start, end, _)) = self.painted_rows.get() {
            self.transcript_scrolled(start, end, cx);
        }
    }

    /// Pill over the bottom edge while the view is scrolled up, so a
    /// reader can return to the newest message with one click.
    fn render_jump_to_latest(&self, cx: &mut Context<Self>) -> Div {
        div()
            .absolute()
            .bottom_3()
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(motion::rise_in(
                widgets::secondary_button("jump-to-latest")
                    .py_1p5()
                    .gap_1()
                    .shadow_md()
                    .bg(gpui::rgb(theme::bg_elevated()))
                    .border_1()
                    .border_color(gpui::rgb(theme::border()))
                    .text_xs()
                    .when(!self.reload_pending, |button| {
                        button.on_click(cx.listener(|this, _event, _window, cx| {
                            if this.pages.after
                                || this.pages.has_missed_live()
                                || (this.pages.snapshot_partial && !this.is_run_active())
                            {
                                this.reload_paged_latest(cx);
                            } else {
                                this.list_state.scroll_to_end();
                            }
                            cx.notify();
                        }))
                    })
                    .child(if self.reload_pending {
                        spinner("jump-to-latest", px(12.), theme::text_secondary())
                    } else {
                        icon("chevron-down", px(12.), theme::text_secondary()).into_any_element()
                    })
                    .child(gpui::text!(if self.reload_pending {
                        tr("chat-history-loading")
                    } else {
                        tr("chat-jump-latest")
                    })),
                "jump-to-latest-reveal",
            ))
    }

    /// The slot under the transcript: the message being sent with its
    /// status line, or the turn's line, both `WAITING_ROW_HEIGHT` tall so
    /// one taking over from the other moves nothing.
    ///
    /// It sits outside the list, so its height is taken from the list's
    /// viewport. When it appears, or its content grows, it opens over
    /// `ENTER` instead of all at once, and the transcript above glides up.
    /// Its content stays pinned to its bottom while the top is clipped. It
    /// shrinks at once: the row taking its place opens from the space it
    /// leaves.
    pub(super) fn render_under_transcript(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let appeared = !self.row_motion.slot_on_screen;
        let snap = std::mem::take(&mut self.row_motion.slot_snap);
        // Only the frame after a send may use the height the composer gave
        // up; a slot that appears later opens from nothing.
        let freed = std::mem::take(&mut self.row_motion.slot_from).as_f32();
        let preview = self.render_send_preview(window, cx);
        let reduced = cx.reduce_motion();
        // Until the turn has a step to carry it, its line waits here.
        let line = self.line_in_slot().then(|| {
            turn::render_line(
                self.live_line(motion::loops_paused(window, cx)),
                "slot",
                &self.messages,
            )
        });
        let slot = &mut self.row_motion;
        slot.slot_on_screen = preview.is_some() || line.is_some();
        if !slot.slot_on_screen {
            slot.slot_open = None;
            slot.slot_natural.set(None);
            slot.slot_shown.set(px(0.));
            return None;
        }
        let now = motion::now();
        // Measured last frame; `None` on the frame it appears.
        let natural = slot.slot_natural.get().map(f32::from);
        if reduced {
            slot.slot_open = None;
            slot.slot_since = None;
        } else if appeared {
            // A send opens it; a task switch or history load shows it at
            // once. It opens from the height the composer gave up as it
            // emptied, so the transcript above does not drop first. Only
            // an opening slot is timed from its appearance: one shown at
            // once is at rest, and whatever grows it later starts then.
            slot.slot_open = (!snap).then(|| motion::Tween::pixels(freed));
            slot.slot_since = (!snap).then_some(now);
        }
        let cap = match (&mut slot.slot_open, natural) {
            (None, None) => None,
            (None, Some(natural)) => {
                if !reduced {
                    slot.slot_open = Some(motion::Tween::pixels(natural));
                }
                None
            }
            // Closed on its first frame while its content is measured.
            (Some(open), None) => {
                window.request_animation_frame();
                Some(px(open.value(now)))
            }
            // A send while the slot already shows (the waiting dots): the
            // composer gives up `freed` on this frame and the message is
            // not measured yet, so the slot takes that height at once and
            // opens the rest from here, as a slot that appears does.
            (Some(open), Some(_)) if freed > 0. => {
                *open = motion::Tween::pixels(open.value(now) + freed);
                slot.slot_since = Some(now);
                window.request_animation_frame();
                Some(px(open.value(now)))
            }
            (Some(open), Some(natural)) => {
                // Shrinking follows the content at once; growing opens.
                // The first opening runs from when the slot appeared, not
                // from the frame its content was first measured.
                if natural < open.value(now) {
                    *open = motion::Tween::pixels(natural);
                }
                let start = slot.slot_since.take().unwrap_or(now);
                open.set(natural, motion::ENTER, start, reduced);
                if open.is_moving(now) {
                    window.request_animation_frame();
                }
                Some(px(open.value(now)))
            }
        };
        let natural_height = slot.slot_natural.clone();
        let shown_height = slot.slot_shown.clone();
        let lined = line.is_some();
        let content = div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .children(preview)
            // Same gutter as the transcript's rows.
            .children(line.map(|line| {
                div()
                    .w_full()
                    .max_w(CONTENT_WIDTH)
                    .mx_auto()
                    .px_6()
                    .child(motion::fade_in(line, "waiting-indicator-reveal"))
            }));
        let under = div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .justify_end()
            .overflow_hidden()
            .when_some(cap, |slot, cap| slot.max_h(cap))
            .child(content)
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(content) = bounds.first() {
                    let height = content.size.height;
                    natural_height.set(Some(height));
                    shown_height.set(cap.map_or(height, |cap| height.min(cap)));
                }
            });
        if !lined {
            return Some(under.into_any_element());
        }
        // The transcript's bottom padding sits under the waiting line, not
        // over it: the line is then where the row that carries it next
        // draws it, so it stays put when the turn's first step arrives.
        Some(
            div()
                .flex_none()
                .w_full()
                .child(under)
                .child(div().h_4())
                .into_any_element(),
        )
    }
}

/// The column for banners and notices under the transcript: the rows' and
/// the composer's width and gutter, so a long message (an MCP server's
/// diagnostic, say) wraps inside it instead of spanning the pane.
fn under_transcript_column() -> Div {
    div()
        .flex_none()
        .w_full()
        .max_w(CONTENT_WIDTH)
        .mx_auto()
        .px_6()
}

/// Height of the row under the transcript that shows a turn's line or,
/// while a message is being sent, its status line. Both take the same
/// slot so one replacing the other moves nothing.
pub(super) const WAITING_ROW_HEIGHT: Pixels = px(36.);

/// Space between the message being sent and its status line: the
/// transcript's bottom padding, so the real row lands where the preview
/// was.
pub(super) const PREVIEW_GAP: Pixels = px(16.);

/// Entrances in the transcript, timed from view state. A `gpui::list`
/// drops a row's element state when it scrolls away, so an entrance kept
/// there would replay; these start times outlive the elements, and a
/// finished one is pruned, so a row animates once.
#[derive(Default)]
pub(super) struct RowMotion {
    /// Rows that arrived live in the task on screen, by item id.
    arrived: HashMap<String, Arrival>,
    /// Natural heights of rows growing into place, measured as they
    /// paint; a row's first frame has none and opens from its start.
    pub(super) heights: Rc<RefCell<HashMap<String, Pixels>>>,
    /// Rows whose details the user just opened, by item id.
    disclosed: HashMap<String, Instant>,
    /// Chunks whose steps the user just showed, by their lead row id.
    unfolded: HashMap<String, Instant>,
    /// When another task's transcript landed.
    switched: Option<Instant>,
    /// The user row that takes over from the send preview on screen,
    /// where the preview's bubble was, and how tall the slot under the
    /// transcript was then.
    handed_off: Option<(String, Option<Bounds<Pixels>>, Pixels)>,
    /// Where the send preview's bubble painted last frame, if it showed.
    pub(super) preview_body: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Rows apply without an entrance (events replayed on reconnect).
    quiet: bool,
    /// The slot under the transcript (a turn's line or the sent message's
    /// status) showed last frame.
    pub(super) slot_on_screen: bool,
    /// The slot's height cap while it opens and after, so it grows rather
    /// than appearing at full height; `None` draws it at its natural height.
    slot_open: Option<motion::Tween>,
    /// The slot's natural height and the height it drew, last frame.
    slot_natural: Rc<Cell<Option<Pixels>>>,
    slot_shown: Rc<Cell<Pixels>>,
    /// The next slot to appear shows at once: it came with a task switch
    /// or a history load, not a send.
    slot_snap: bool,
    /// When the slot last appeared, for its first opening.
    slot_since: Option<Instant>,
    /// The height the next slot to appear opens from: what the composer
    /// gave up when a send emptied it.
    slot_from: Pixels,
}

#[derive(Clone, Copy)]
struct Arrival {
    at: Instant,
    grow: Option<Grow>,
}

/// How a row that arrived at the followed tail opens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Grow {
    /// Height it opens from: 0, or the space a vanished preview or
    /// waiting row left, so the rows above stay put on the first frame.
    pub(super) from: Pixels,
    /// Window y its content starts at (the preview's bubble), easing to
    /// its own place; such a row is already visible and does not fade.
    pub(super) glide_from: Option<Pixels>,
}

/// A row's entrance at one moment.
pub(super) struct Entrance {
    pub(super) progress: f32,
    pub(super) grow: Option<Grow>,
    pub(super) natural: Option<Pixels>,
}

impl RowMotion {
    /// A row was added live; history, paging and snapshots never call this.
    /// `at_tail`: the list follows its tail, so the row grows into place;
    /// otherwise it only fades and rises.
    pub(super) fn arrive(&mut self, id: &str, now: Instant, at_tail: bool) {
        let handed_off = self.handed_off.take();
        if self.quiet {
            return;
        }
        let grow = match handed_off {
            // The preview's bubble becomes this row: it opens from the
            // space the bubble left (all of the slot but the status line
            // that stays) and glides from where the bubble was.
            Some((handed, body, slot)) if handed == id => {
                let Some(body) = body.filter(|_| at_tail) else {
                    return;
                };
                Some(Grow {
                    from: (slot - WAITING_ROW_HEIGHT).max(px(0.)),
                    glide_from: Some(body.origin.y),
                })
            }
            _ => at_tail.then_some(Grow {
                from: px(0.),
                glide_from: None,
            }),
        };
        self.arrived
            .insert(id.to_owned(), Arrival { at: now, grow });
    }

    /// The row `id` also takes the place of `height` that left the space
    /// under the transcript (the waiting row or the preview's status).
    pub(super) fn open_from_more(&mut self, id: &str, height: Pixels) {
        if let Some(Arrival {
            grow: Some(grow), ..
        }) = self.arrived.get_mut(id)
        {
            grow.from += height;
        }
    }

    /// A send emptied the composer, which gets `freed` shorter on the next
    /// frame. The slot that send shows opens from that height.
    pub(super) fn open_slot_from(&mut self, freed: Pixels) {
        self.slot_from = freed;
    }

    /// The slot's height on screen last frame.
    pub(super) fn slot_height(&self) -> Pixels {
        self.slot_shown.get()
    }

    /// The next row with `id` replaces the send preview on screen.
    pub(super) fn hand_off(&mut self, id: String) {
        self.handed_off = Some((id, self.preview_body.get(), self.slot_shown.get()));
    }

    /// Apply rows without an entrance until called again with `false`.
    pub(super) fn set_quiet(&mut self, quiet: bool) {
        self.quiet = quiet;
    }

    /// A live row took its persisted id; its entrance carries on.
    pub(super) fn rekey(&mut self, old: &str, new: &str) {
        if let Some(arrival) = self.arrived.remove(old) {
            self.arrived.insert(new.to_owned(), arrival);
        }
        if let Some(at) = self.disclosed.remove(old) {
            self.disclosed.insert(new.to_owned(), at);
        }
        if let Some(at) = self.unfolded.remove(old) {
            self.unfolded.insert(new.to_owned(), at);
        }
        let mut heights = self.heights.borrow_mut();
        if let Some(height) = heights.remove(old) {
            heights.insert(new.to_owned(), height);
        }
    }

    /// The user opened or closed a row's details. Closing is immediate.
    pub(super) fn disclose(&mut self, id: &str, open: bool, now: Instant) {
        if open {
            self.disclosed.insert(id.to_owned(), now);
        } else {
            self.disclosed.remove(id);
        }
    }

    /// The user showed or folded a chunk. Folding is immediate.
    pub(super) fn disclose_chunk(&mut self, lead: &str, open: bool, now: Instant) {
        if open {
            self.unfolded.insert(lead.to_owned(), now);
        } else {
            self.unfolded.remove(lead);
        }
    }

    /// Another task's transcript landed.
    pub(super) fn switch_task(&mut self, now: Instant) {
        self.switched = Some(now);
    }

    /// A new transcript replaced every row; none of them is arriving.
    pub(super) fn clear_rows(&mut self) {
        self.arrived.clear();
        self.heights.borrow_mut().clear();
        self.disclosed.clear();
        self.unfolded.clear();
        self.handed_off = None;
        self.slot_snap = true;
    }

    /// The empty state shows: nothing sits under a transcript, and the next
    /// slot to appear comes with a send, so it opens.
    pub(super) fn show_empty_state(&mut self) {
        self.slot_on_screen = false;
        self.slot_snap = false;
    }

    /// The row's entrance, or `None` for a row that did not arrive live or
    /// has settled.
    pub(super) fn entrance(&self, id: &str, now: Instant, reduced: bool) -> Option<Entrance> {
        let arrival = self.arrived.get(id)?;
        let progress = motion::progress(arrival.at, motion::ENTER, now, reduced);
        (progress < 1.).then(|| Entrance {
            progress,
            grow: arrival.grow,
            natural: arrival
                .grow
                .and_then(|_| self.heights.borrow().get(id).copied()),
        })
    }

    /// Progress of the row's entrance; 1 when it has none.
    #[cfg(test)]
    pub(super) fn arrival(&self, id: &str, now: Instant, reduced: bool) -> f32 {
        self.entrance(id, now, reduced)
            .map_or(1., |entrance| entrance.progress)
    }

    /// Progress of the fade of details the user just opened.
    pub(super) fn disclosure(&self, id: &str, now: Instant, reduced: bool) -> f32 {
        self.disclosed
            .get(id)
            .map_or(1., |at| motion::progress(*at, motion::REVEAL, now, reduced))
    }

    /// Progress of the fade of steps the user just showed.
    pub(super) fn chunk_disclosure(&self, lead: &str, now: Instant, reduced: bool) -> f32 {
        self.unfolded
            .get(lead)
            .map_or(1., |at| motion::progress(*at, motion::REVEAL, now, reduced))
    }

    /// Progress of the fade of a task's transcript after a switch.
    pub(super) fn switch_progress(&self, now: Instant, reduced: bool) -> f32 {
        self.switched
            .map_or(1., |at| motion::progress(at, motion::REVEAL, now, reduced))
    }

    /// Drop what has finished; true while something still moves, so the
    /// caller asks for another frame.
    pub(super) fn settle(&mut self, now: Instant, reduced: bool) -> bool {
        if reduced {
            self.arrived.clear();
            self.heights.borrow_mut().clear();
            self.disclosed.clear();
            self.unfolded.clear();
            self.switched = None;
            return false;
        }
        let running = |at: &Instant, duration| now.saturating_duration_since(*at) < duration;
        self.arrived
            .retain(|_, arrival| running(&arrival.at, motion::ENTER.duration));
        self.heights
            .borrow_mut()
            .retain(|id, _| self.arrived.contains_key(id));
        self.disclosed
            .retain(|_, at| running(at, motion::REVEAL.duration));
        self.unfolded
            .retain(|_, at| running(at, motion::REVEAL.duration));
        self.switched = self
            .switched
            .filter(|at| running(at, motion::REVEAL.duration));
        !self.arrived.is_empty()
            || !self.disclosed.is_empty()
            || !self.unfolded.is_empty()
            || self.switched.is_some()
    }
}

/// A row opening at the tail: its box eases from `grow.from` to its
/// natural height, clipped, so the rows above glide up rather than jump.
/// Its natural height is measured from the unclipped content each frame,
/// so a reply streaming in meanwhile still ends at its true height.
fn grow_in(
    row: Div,
    progress: f32,
    grow: Grow,
    natural: Option<Pixels>,
    heights: Rc<RefCell<HashMap<String, Pixels>>>,
    id: String,
) -> gpui::AnyElement {
    let eased = motion::ease_out_cubic(progress);
    let height = natural.map_or(grow.from, |natural| {
        grow.from + (natural - grow.from) * eased
    });
    let content = div().absolute().top_0().left_0().right_0().child(row);
    let content = match grow.glide_from {
        Some(from_y) => motion::glide_from(content, from_y, progress).into_any_element(),
        None => content
            .opacity(motion::ease_out_quint(progress))
            .into_any_element(),
    };
    div()
        .relative()
        .h(height)
        .overflow_hidden()
        .child(content)
        .on_children_prepainted(move |bounds, _, _| {
            if let Some(content) = bounds.first() {
                heights.borrow_mut().insert(id.clone(), content.size.height);
            }
        })
        .into_any_element()
}

/// First and past-last transcript rows painted in view in the last frame,
/// and how far the view's top is into the first.
pub(super) type PaintedRows = Rc<Cell<Option<(usize, usize, Pixels)>>>;

/// A list row that notes when it paints in view: a wheel elsewhere in the
/// pane reports the rows on screen like the list's own wheel, and a turn
/// opening its steps holds the first of them where it is.
fn track_row(row: Div, ix: usize, painted_rows: &PaintedRows) -> Div {
    // Only rows the list places in view are prepainted here; rows
    // measured for overdraw are not, and a focused row kept alive
    // off screen lands outside the mask.
    let painted_rows = painted_rows.clone();
    div()
        .child(row)
        .on_children_prepainted(move |bounds, window, _cx| {
            let view = window.content_mask().bounds;
            let Some(row) = bounds
                .first()
                .filter(|row| row.top() < view.bottom() && row.bottom() > view.top())
            else {
                return;
            };
            let into = view.top() - row.top();
            painted_rows.set(Some(match painted_rows.get() {
                Some((start, end, _)) if ix < start => (ix, end, into),
                Some((start, end, top)) => (start, end.max(ix + 1), top),
                None => (ix, ix + 1, into),
            }));
        })
}

/// A row with the entrance of one that arrived live.
fn enter_row(
    row: Div,
    entrance: Option<Entrance>,
    id: &str,
    heights: &Rc<RefCell<HashMap<String, Pixels>>>,
) -> gpui::AnyElement {
    match entrance {
        None => row.into_any_element(),
        // Scrolled up: paint offset and opacity only, so nothing on
        // screen moves.
        Some(Entrance {
            progress,
            grow: None,
            ..
        }) => motion::arrive(row, progress).into_any_element(),
        // At the tail: the row opens to its height and the rows above
        // glide up with it.
        Some(Entrance {
            progress,
            grow: Some(grow),
            natural,
        }) => grow_in(row, progress, grow, natural, heights.clone(), id.to_owned()),
    }
}

pub(super) fn render_timeline_item(
    item: &AgentTimelineItem,
    revision: u64,
    expanded: bool,
    transcript: &TranscriptCtx,
) -> gpui::AnyElement {
    let item_id = item.id.clone();
    let (role, label): (Option<gpui::Role>, Option<SharedString>) = match item.item_type.as_str() {
        "message" if item.role.as_deref() == Some("user") => {
            (Some(gpui::Role::Article), Some(tr("chat-you")))
        }
        "message" => (Some(gpui::Role::Article), Some("Maple".into())),
        "error" => (
            Some(gpui::Role::Alert),
            error_presentation(item, transcript.local_error_text, transcript.messages).0,
        ),
        _ => (None, None),
    };
    let description = (item.item_type == "error").then(|| {
        error_presentation(item, transcript.local_error_text, transcript.messages)
            .1
            .map(|text| text.to_string())
            .unwrap_or_default()
    });
    let item = match item.item_type.as_str() {
        "message" => render_message(item, revision, transcript),
        "thinking" | "reasoning" => render_thinking(item, revision, expanded, transcript),
        "tool" | "toolCall" => {
            // Dispatch on payload shape; runtime titles are humanized
            // ("todo write", "ask user") and vary by detail suffix.
            if has_tool_input(item, "todos") {
                // The pinned card above the composer shows an unfinished
                // list; a finished one stays here as a foldable row.
                match render_finished_plan(item, revision, expanded, transcript) {
                    Some(plan) => plan,
                    None => return div().into_any_element(),
                }
            } else {
                // Only the first-party editing tools carry replacements
                // here. An unrelated MCP payload may have the same keys.
                let diff = changed_path(item).is_some();
                render_tool(item, revision, expanded, diff, transcript)
            }
        }
        "error" => render_error(item, transcript),
        "permission" => render_permission_row(item),
        _ => render_system(item, transcript),
    };
    // Per-item spacing (instead of a container gap) keeps non-renderable
    // items from producing phantom gaps. Steps joined by the thread's rail
    // sit flush, so the rail has no break. Rows a screen reader should
    // announce get a role, a sender, and their position in the
    // conversation; the others stay plain containers.
    let row = div().when(!transcript.rail.1, |row| row.pb_2()).child(item);
    match role {
        Some(role) => {
            let (position, count) = transcript.position;
            let row_id = SharedString::from(format!("timeline-row-{item_id}"));
            row.id(row_id.clone())
                .debug_selector(move || row_id.to_string())
                .role(role)
                .when_some(label, |row, label| row.aria_label(label))
                .when_some(description, |row, text| row.aria_description(text))
                .accessibility_id(item_id)
                .aria_position_in_set(position)
                .aria_size_of_set(count)
                .into_any_element()
        }
        None => row.into_any_element(),
    }
}

pub(super) struct AttachmentRef<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub mime: &'a str,
    pub size: u64,
    pub unavailable: bool,
}

pub(super) fn attachment_metadata(
    item: &AgentTimelineItem,
) -> impl Iterator<Item = AttachmentRef<'_>> {
    item.input
        .as_ref()
        .and_then(|input| input.get("attachments"))
        .and_then(|items| items.as_array())
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str()?;
            let name = entry.get("name")?.as_str()?;
            let mime = entry
                .get("mimeType")
                .and_then(|value| value.as_str())
                .unwrap_or("application/octet-stream");
            let size = entry
                .get("size")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            Some(AttachmentRef {
                id,
                name,
                mime,
                size,
                unavailable: mime == "image/unknown",
            })
        })
}

/// Hover-revealed button that rewinds the conversation to just before a
/// prompt. Shown only on the rows the caller decided could be rewound.
/// Keyboard focus reveals it too, on a fill of its own, so the focus ring
/// surrounds a readable label.
fn rewind_message_button(
    item_id: &str,
    group: &SharedString,
    chat: &gpui::WeakEntity<ChatScreen>,
) -> crate::ui::motion::HoverBackground {
    let label = tr("chat-rewind-label");
    let id = item_id.to_string();
    let chat = chat.clone();
    let row_id = id.clone();
    div()
        .id(SharedString::from(format!("rewind-message-{item_id}")))
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .debug_selector({
            let id = id.clone();
            move || format!("rewind-message-{id}")
        })
        .tooltip(widgets::tooltip(label, None))
        .flex()
        .items_center()
        .gap_1()
        .px_1p5()
        .py_0p5()
        .rounded(theme::RADIUS_SM)
        .text_xs()
        .text_color(gpui::rgb(theme::text_muted()))
        .opacity(0.)
        .group_hover(group.clone(), |style| style.opacity(1.))
        .key_context("Button")
        .tab_index(0)
        .focus_visible(|style| {
            widgets::focus_ring_on(gpui::rgb(theme::bg_sidebar_pill()))(style.opacity(1.))
        })
        .hover(|style| {
            style
                .text_color(gpui::rgb(theme::text_secondary()))
                .cursor_pointer()
        })
        .hover_bg(gpui::rgb(theme::bg_sidebar_pill()))
        // Enter and Space reach here as a keyboard click on release.
        .on_click(move |_event, _window, cx| {
            cx.stop_propagation();
            chat.update(cx, |chat, cx| chat.request_rewind_for_row(&row_id, cx))
                .ok();
        })
        .on_key_down(ChatScreen::sidebar_button_key_down)
        .child(icon("undo-2", px(12.), theme::text_secondary()))
        .child(gpui::text!(
            id = SharedString::from(format!("rewind-label-{item_id}")),
            tr("chat-rewind")
        ))
}

/// All file references count as message content, including retired images.
pub(super) fn attachment_refs(item: &AgentTimelineItem) -> impl Iterator<Item = (&str, &str)> {
    attachment_metadata(item).map(|attachment| (attachment.id, attachment.name))
}

/// Every picture a row draws: its image attachments and the pictures a
/// reply names in Markdown, which its row lists under `markdownImages`.
pub(super) fn picture_ids(item: &AgentTimelineItem) -> impl Iterator<Item = &str> {
    image_attachment_refs(item)
        .map(|(id, _)| id)
        .chain(markdown_pictures(item).map(|(_, id)| id))
}

/// `(destination, attachment)` of each picture a reply names in Markdown.
pub(super) fn markdown_pictures(item: &AgentTimelineItem) -> impl Iterator<Item = (&str, &str)> {
    item.input
        .as_ref()
        .filter(|_| item.item_type == "message" && item.role.as_deref() != Some("user"))
        .and_then(|input| input.get(maple_agent::store::MARKDOWN_IMAGES_KEY))
        .and_then(|pictures| pictures.as_array())
        .into_iter()
        .flatten()
        .filter_map(|picture| {
            let mime = picture.get("mimeType")?.as_str()?;
            mime.starts_with("image/").then_some(())?;
            Some((
                picture.get("source")?.as_str()?,
                picture.get("id")?.as_str()?,
            ))
        })
}

/// Only renderable image references need bytes. Generic files and known retired
/// images never occupy the thumbnail request queue.
pub(super) fn image_attachment_refs(
    item: &AgentTimelineItem,
) -> impl Iterator<Item = (&str, &str)> {
    attachment_metadata(item)
        .filter(|attachment| attachment.mime.starts_with("image/") && !attachment.unavailable)
        .map(|attachment| (attachment.id, attachment.name))
}

/// Hover-revealed button that copies one message's text.
fn copy_message_button(
    item_id: &str,
    group: &SharedString,
    text: SharedString,
    view: Option<gpui::EntityId>,
) -> crate::ui::motion::HoverBackground {
    widgets::copy_button(
        SharedString::from(format!("copy-message-{item_id}")),
        text,
        Some(group),
        view,
    )
}

/// When a message was sent, revealed beside its actions on hover: the
/// clock for today, otherwise the date too.
fn timestamp_label(item: &AgentTimelineItem, group: &SharedString, messages: &MessageCache) -> Div {
    let sent = chrono::DateTime::<chrono::Local>::from(
        std::time::UNIX_EPOCH + std::time::Duration::from_millis(item.created_ms as u64),
    );
    let today = chrono::Local::now().date_naive();
    let text = messages.computed(
        "chat-timestamp",
        &format!("{}:{today}", item.created_ms),
        || {
            if sent.date_naive() == today {
                return sent.format("%H:%M").to_string().into();
            }
            let month = tr(match chrono::Datelike::month(&sent) {
                1 => "chat-month-1",
                2 => "chat-month-2",
                3 => "chat-month-3",
                4 => "chat-month-4",
                5 => "chat-month-5",
                6 => "chat-month-6",
                7 => "chat-month-7",
                8 => "chat-month-8",
                9 => "chat-month-9",
                10 => "chat-month-10",
                11 => "chat-month-11",
                12 => "chat-month-12",
                _ => unreachable!("chrono month"),
            });
            messages.get(
                "chat-message-date",
                [
                    ("month", month.to_string().into()),
                    ("day", chrono::Datelike::day(&sent).into()),
                    ("time", sent.format("%H:%M").to_string().into()),
                ],
            )
        },
    );
    div()
        .text_xs()
        .text_color(gpui::rgb(theme::text_faint()))
        .opacity(0.)
        .group_hover(group.clone(), |style| style.opacity(1.))
        .child(text)
}

// Fix both the layout box and the painted image size: max constraints alone
// let an image's intrinsic dimensions escape the transcript's measured row.
pub(super) const ATTACHMENT_THUMBNAIL_SIZE: Pixels = px(72.);

/// `bubble` worn as your message's bubble: its fill, line, relief, text
/// color and any metal set into it, shaped as the material shapes cards.
/// The transcript, the message being sent and a side question all wear
/// this one, so none drifts from the others. The metal is its first child:
/// add content after.
pub(super) fn user_bubble(bubble: Div) -> Div {
    bubble
        .relative()
        .map(|bubble| theme::plate(bubble, theme::RADIUS_MD))
        .bg(gpui::rgb(theme::bg_user_bubble()))
        .shadow(theme::relief(theme::Part::Card))
        .border_1()
        .border_color(gpui::rgb(theme::user_bubble_border()))
        .text_color(gpui::rgb(theme::bubble_text()))
        .children(theme::bubble_inlay(theme::RADIUS_MD - px(1.)))
}

/// The row of a user message's attachments, above its text. The message
/// being sent draws the same row with the same pieces, so the real row
/// changes nothing on screen when it takes over.
pub(super) fn attachment_row() -> Div {
    div()
        .max_w(gpui::relative(0.75))
        .flex()
        .flex_wrap()
        .justify_end()
        .gap_2()
        .mb_1()
}

/// An image attachment in a message: the whole picture inside a fixed box.
pub(super) fn attachment_thumbnail(image: Arc<gpui::Image>) -> Div {
    div()
        .flex_none()
        .size(ATTACHMENT_THUMBNAIL_SIZE)
        .rounded(theme::RADIUS_SM)
        .overflow_hidden()
        .bg(gpui::rgb(theme::bg_elevated()))
        .border_1()
        .border_color(gpui::rgb(theme::border()))
        .child(
            gpui::img(gpui::ImageSource::Image(image))
                .size_full()
                .aspect_square()
                .object_fit(gpui::ObjectFit::Contain)
                // gpui clips to rectangles, so the picture rounds its own
                // corners: one that fills the box would poke past the
                // box's.
                .rounded(theme::RADIUS_SM),
        )
}

/// Widest a reply's picture shows, and tallest.
const MARKDOWN_PICTURE_WIDTH: f32 = 720.;
const MARKDOWN_PICTURE_HEIGHT: f32 = 480.;

/// A picture a reply names in Markdown, whole and in its own shape: as wide
/// as the message allows up to 720pt, at most 480pt tall, never enlarged
/// past its own pixels. Until its copy loads, its alternative text shows.
fn render_markdown_picture(
    source: &SharedString,
    alt: &SharedString,
    ordinal: u64,
    pictures: &HashMap<String, String>,
    transcript: &TranscriptCtx,
) -> Div {
    let picture = pictures
        .get(source.as_str())
        .and_then(|id| Some((id, transcript.attachment_images.get(id)?)));
    let Some((id, image)) = picture else {
        return rich_text::plain_paragraph(
            alt.clone(),
            transcript.render.for_block(ordinal as usize),
            transcript.render,
        );
    };
    transcript
        .drawn_pictures
        .borrow_mut()
        .insert(Arc::as_ptr(image) as usize);
    let (ratio, width) = match transcript.attachment_dimensions.get(id) {
        Some(&(width, height)) if width > 0 && height > 0 => {
            let ratio = width as f32 / height as f32;
            (
                ratio,
                MARKDOWN_PICTURE_WIDTH
                    .min(MARKDOWN_PICTURE_HEIGHT * ratio)
                    .min(width as f32),
            )
        }
        // A picture whose header gave no size letterboxes in a wide box.
        _ => (16. / 9., MARKDOWN_PICTURE_WIDTH),
    };
    let shown = Arc::clone(image);
    let attachment_id = id.clone();
    let chat = transcript.chat.clone();
    let label = if alt.is_empty() {
        tr("chat-attachment-image")
    } else {
        alt.clone()
    };
    let key = format!("{}-{ordinal}", transcript.render.id_seed);
    let card = div()
        // The box, not the picture, takes the shape: GPUI gives a picture
        // its own pixel height whenever its width is a fraction.
        .w_full()
        .max_w(px(width))
        .aspect_ratio(ratio)
        .rounded(theme::RADIUS_MD)
        .overflow_hidden()
        .bg(gpui::rgb(theme::bg_elevated()))
        .border_1()
        .border_color(gpui::rgb(theme::border()))
        .child(
            gpui::img(gpui::ImageSource::Image(Arc::clone(image)))
                // GPUI plays a GIF's frames only for an image with an id.
                .id(SharedString::from(format!("markdown-picture-{key}")))
                .size_full()
                .object_fit(gpui::ObjectFit::Contain)
                .rounded(theme::RADIUS_MD),
        )
        .id(SharedString::from(format!("markdown-image-{key}")))
        .debug_selector({
            let id = id.clone();
            move || format!("markdown-image-{id}")
        })
        .role(gpui::Role::Button)
        .aria_label(label)
        .key_context("Button")
        .tab_index(0)
        .focus_visible(widgets::focus_ring)
        .hover_bg(theme::overlay_hover())
        .hover(|style| style.cursor_pointer())
        .on_click(move |_event, _window, cx| {
            chat.update(cx, |chat, cx| {
                chat.open_attachment(&attachment_id, Arc::clone(&shown), cx);
            })
            .ok();
        })
        .on_key_down(ChatScreen::sidebar_button_key_down);
    div().w_full().child(card)
}

/// An attachment with no picture to show: its name and what it is. Long
/// file names stay within the message.
pub(super) fn attachment_chip(name: SharedString, detail: SharedString) -> Div {
    div()
        .min_w_0()
        .max_w_full()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py_0p5()
        .rounded(theme::RADIUS_SM)
        .bg(gpui::rgb(theme::bg_elevated()))
        .text_xs()
        .text_color(gpui::rgb(theme::text_secondary()))
        .child(icon("paperclip", px(12.), theme::text_secondary()))
        .child(
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(div().truncate().child(gpui::text!(name)))
                .child(
                    div()
                        .text_color(gpui::rgb(theme::text_muted()))
                        .child(gpui::text!(detail)),
                ),
        )
}

fn render_attachment(
    attachment: &super::cache::AttachmentDisplay,
    transcript: &TranscriptCtx,
) -> gpui::AnyElement {
    let id = attachment.id.as_str();
    // A message that was just sent shows the picture its draft had until
    // the stored one arrives, so the thumbnail never gives way to a name.
    let image = transcript
        .attachment_images
        .get(id)
        .or_else(|| transcript.attachment_previews.get(id));
    if let Some(image) = image {
        transcript
            .drawn_pictures
            .borrow_mut()
            .insert(Arc::as_ptr(image) as usize);
        let shown = Arc::clone(image);
        let attachment_id = attachment.id.clone();
        let chat = transcript.chat.clone();
        attachment_thumbnail(Arc::clone(image))
            .id(SharedString::from(format!("attachment-{id}")))
            .debug_selector({
                let id = attachment.id.clone();
                move || format!("attachment-thumbnail-{id}")
            })
            .role(gpui::Role::Button)
            .aria_label(attachment.name.clone())
            .key_context("Button")
            .tab_index(0)
            .focus_visible(widgets::focus_ring)
            .hover_bg(theme::overlay_hover())
            .hover(|style| style.cursor_pointer())
            .on_click(move |_event, _window, cx| {
                chat.update(cx, |chat, cx| {
                    chat.open_attachment(&attachment_id, Arc::clone(&shown), cx);
                })
                .ok();
            })
            .on_key_down(ChatScreen::sidebar_button_key_down)
            .into_any_element()
    } else {
        let unavailable = attachment.unavailable || transcript.attachment_failures.contains(id);
        // Retain the name and availability while the bytes load, or if the
        // attachment was removed.
        attachment_chip(
            attachment.name.clone(),
            if unavailable {
                tr("chat-image-unavailable")
            } else {
                attachment.detail.clone()
            },
        )
        .id(SharedString::from(format!("attachment-{id}")))
        .into_any_element()
    }
}

fn render_message(item: &AgentTimelineItem, revision: u64, transcript: &TranscriptCtx) -> Div {
    let ctx = transcript.render;
    let chat = transcript.chat;
    let is_user = item.role.as_deref() == Some("user");
    let text = item.text.as_deref().unwrap_or("");
    let derived = transcript.derived.get(item, revision);
    let has_attachments = !derived.attachments.is_empty();
    if text.trim().is_empty() && !(is_user && has_attachments) {
        return div();
    }
    let group = SharedString::from(format!("message-{}", item.id));
    // The display text is already shaped and cached for this revision;
    // the buttons share it instead of copying the message per frame.
    let display = transcript.derived.get(item, revision).text.clone();
    let copy = (!text.trim().is_empty())
        .then(|| copy_message_button(&item.id, &group, display.clone(), transcript.render.view));
    let rewind =
        is_user && transcript.rewind_available && transcript.rewind_rows.contains(&item.id);
    if is_user {
        let user_ctx = RenderCtx {
            selection: ctx.selection.clone(),
            base_ordinal: ctx.base_ordinal.map(|base| base + 2048),
            focus: ctx.focus.clone(),
            id_seed: format!("{}#user", ctx.id_seed),
            view: ctx.view,
            on_link: None,
        };
        let ordinal = user_ctx.base_ordinal;
        div()
            .group(group.clone())
            .flex()
            .flex_col()
            .items_end()
            .gap_0p5()
            .when(has_attachments, |message| {
                message.child(
                    attachment_row().children(
                        derived
                            .attachments
                            .iter()
                            .map(|attachment| render_attachment(attachment, transcript)),
                    ),
                )
            })
            .when(!text.trim().is_empty(), |message| {
                message.child(
                    user_bubble(typography::chat_reading(div()))
                        .debug_selector({
                            let id = item.id.clone();
                            move || format!("message-bubble-{id}")
                        })
                        .max_w(gpui::relative(0.75))
                        .px_4()
                        .py_2()
                        .child(rich_text::plain_paragraph(
                            display.clone(),
                            ordinal,
                            &user_ctx,
                        )),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(timestamp_label(item, &group, transcript.messages))
                    .children(copy)
                    .when(rewind, |row| {
                        row.child(rewind_message_button(&item.id, &group, transcript.chat))
                    }),
            )
    } else {
        typography::chat_reading(div())
            .group(group.clone())
            .max_w_full()
            .pr_2()
            .flex()
            .flex_col()
            .gap_0p5()
            .text_color(gpui::rgb(theme::text_primary()))
            .child(markdown::render_with_media(
                &transcript
                    .markdown_cache
                    .get(&item.id, MarkdownKind::Body, revision, text),
                ctx,
                |source, alt, ordinal| {
                    render_markdown_picture(source, alt, ordinal, &derived.pictures, transcript)
                },
            ))
            .children(copy.map(|button| {
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(button)
                    .when(transcript.speech_available, |row| {
                        let speech = transcript.speech.filter(|speech| speech.item_id == item.id);
                        row.child(speak_message_button(
                            &item.id,
                            &group,
                            display.clone(),
                            speech,
                            chat.clone(),
                        ))
                    })
                    .child(timestamp_label(item, &group, transcript.messages))
            }))
            .children(transcript.changes.as_ref().map(|card| {
                changes::render_changes(card, &item.id, transcript.chat, transcript.messages)
            }))
    }
}

fn render_thinking(
    item: &AgentTimelineItem,
    revision: u64,
    expanded: bool,
    transcript: &TranscriptCtx,
) -> Div {
    let text = transcript.derived.get(item, revision).text.clone();
    let id = SharedString::from(format!("thinking-toggle-{}", item.id));
    if text.trim().is_empty() {
        // Nothing to open yet.
        return step::step(
            "brain",
            StepState::Running,
            transcript.rail,
            step::step_header(id)
                .text_color(gpui::rgb(StepState::Running.ink()))
                .child(tr("chat-thinking")),
            None,
        );
    }
    let item_id = item.id.clone();
    let chat = transcript.chat.clone();
    // The model summary stands in for the generic "Thinking" label.
    let title = transcript
        .tool_summaries
        .get(&item.id)
        .cloned()
        .unwrap_or_else(|| {
            crate::ui::timeline_labels::title(item, transcript.messages)
                .unwrap_or_else(|| tr("chat-thinking-title"))
        });
    // Only the header toggles, so clicks in the body still select text.
    let header = step::step_header(id)
        .role(gpui::Role::DisclosureTriangle)
        .aria_label(title.clone())
        .aria_expanded(expanded)
        .cursor_pointer()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(gpui::rgb(StepState::Done.ink()))
        .child(
            div()
                // Same prose-summary rule as a tool call's title.
                .min_w_0()
                .truncate()
                .debug_selector(|| "thinking-title".to_string())
                .child(title),
        )
        .child(motion::chevron(
            SharedString::from(format!("thinking-chevron-{}", item.id)),
            expanded,
            px(14.),
            theme::text_muted(),
        ))
        .hover_bg(theme::overlay_hover())
        .on_click(move |_event, _window, cx: &mut gpui::App| {
            chat.update(cx, |chat, cx| {
                chat.toggle_tool(&item_id, cx);
            })
            .ok();
        });
    let details = expanded.then(|| {
        revealed(
            typography::chat_reading(div())
                .text_color(gpui::rgb(theme::text_secondary()))
                .child(markdown::render_with(
                    &transcript
                        .markdown_cache
                        .get(&item.id, MarkdownKind::Body, revision, &text),
                    transcript.render,
                )),
            transcript.reveal,
        )
        .into_any_element()
    });
    step::step("brain", StepState::Done, transcript.rail, header, details)
}

/// Details the user just opened fade in; `reveal` is how far along they
/// are. Their height is there at once, so the list measures it once.
fn revealed<E: Styled>(details: E, reveal: f32) -> E {
    if reveal < 1. {
        details.opacity(motion::ease_out_quint(reveal))
    } else {
        details
    }
}

/// What a step says after its title when it did not simply run and
/// finish. A running step says nothing: it is dim, and the turn's line is
/// the one thing that moves. `allowed`: the user let the call run.
fn step_outcome(state: StepState, allowed: bool) -> Option<Div> {
    let (label, color) = match state {
        StepState::Waiting => (tr("chat-status-waiting"), theme::accent_ink()),
        StepState::Denied => (tr("chat-status-denied"), theme::text_muted()),
        StepState::Failed => (tr("chat-status-failed"), theme::status_error()),
        StepState::Stopped => (tr("chat-status-stopped"), theme::text_muted()),
        StepState::Running | StepState::Done if allowed => {
            (tr("chat-status-allowed"), theme::text_muted())
        }
        StepState::Running | StepState::Done => return None,
    };
    Some(
        div()
            .debug_selector(|| "step-outcome".to_string())
            .flex_none()
            .font_weight(gpui::FontWeight::NORMAL)
            .text_xs()
            .text_color(gpui::rgb(color))
            .child(gpui::text!(label)),
    )
}

/// True when the tool call input has the given top-level key.
pub(super) fn has_tool_input(item: &AgentTimelineItem, key: &str) -> bool {
    item.input
        .as_ref()
        .and_then(|value| value.as_object())
        .is_some_and(|map| map.contains_key(key))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlanStatus {
    Pending,
    InProgress,
    Completed,
}

/// One row of a todo_write list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlanEntry {
    pub(super) content: SharedString,
    pub(super) status: PlanStatus,
}

/// One subagent working for the selected task.
#[derive(Clone, Debug)]
pub(super) struct ActiveSubagent {
    /// Row ID of the agent, shared by every event about it.
    pub(super) id: String,
    /// What the subagent was asked to do.
    pub(super) task: SharedString,
    /// It works in the background; the task collects the result later.
    pub(super) background: bool,
    /// When the card first showed it, for the elapsed time.
    pub(super) started: std::time::Instant,
    /// The tool it called most recently, if any.
    pub(super) activity: Option<SharedString>,
    /// Set for an external agent (Codex), which the user can stop.
    pub(super) external: Option<ExternalAgentRef>,
}

/// A click handler for the Stop control of an external agent's row.
pub(super) type StopHandler = Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static>;

/// The activity payload an external agent's tool row carries, if any.
pub(super) fn external_agent_activity(item: &AgentTimelineItem) -> Option<ExternalAgentActivity> {
    if !matches!(item.item_type.as_str(), "tool" | "toolCall") {
        return None;
    }
    let payload = item
        .output
        .as_ref()?
        .get("structuredContent")?
        .get(EXTERNAL_AGENT_ACTIVITY_KEY)?;
    serde_json::from_value(payload.clone()).ok()
}

/// True when the row belongs to an external agent turn. Cheap: a key
/// lookup, no parse.
pub(super) fn has_external_agent_activity(item: &AgentTimelineItem) -> bool {
    matches!(item.item_type.as_str(), "tool" | "toolCall")
        && item
            .output
            .as_ref()
            .and_then(|output| output.get("structuredContent"))
            .is_some_and(|content| content.get(EXTERNAL_AGENT_ACTIVITY_KEY).is_some())
}

/// The todo list carried by a todo_write tool item, or `None` for any
/// other item.
pub(super) fn plan_entries(item: &AgentTimelineItem) -> Option<Vec<PlanEntry>> {
    if !matches!(item.item_type.as_str(), "tool" | "toolCall") {
        return None;
    }
    let todos = item.input.as_ref()?.get("todos")?.as_array()?;
    Some(
        todos
            .iter()
            .map(|todo| PlanEntry {
                content: todo
                    .get("content")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
                    .to_string()
                    .into(),
                status: match todo.get("status").and_then(|value| value.as_str()) {
                    Some("completed") => PlanStatus::Completed,
                    Some("in_progress") => PlanStatus::InProgress,
                    _ => PlanStatus::Pending,
                },
            })
            .collect(),
    )
}

/// A list with every entry checked off. An empty list clears the plan and
/// is never finished.
pub(super) fn plan_finished(plan: &[PlanEntry]) -> bool {
    !plan.is_empty()
        && plan
            .iter()
            .all(|entry| entry.status == PlanStatus::Completed)
}

/// The transcript row of a finished todo list: a step that opens like a
/// tool call's, or `None` while the list is unfinished and the pinned card
/// shows it.
fn render_finished_plan(
    item: &AgentTimelineItem,
    revision: u64,
    details: bool,
    transcript: &TranscriptCtx,
) -> Option<Div> {
    let derived = transcript.derived.get(item, revision);
    let plan = derived.plan.as_deref().filter(|plan| plan_finished(plan))?;
    let count = format!("{}/{}", plan.len(), plan.len());
    let item_id = item.id.clone();
    let chat = transcript.chat.clone();
    let header = step::step_header(SharedString::from(format!("plan-toggle-{item_id}")))
        .debug_selector(|| "plan-row".to_string())
        .role(gpui::Role::DisclosureTriangle)
        .aria_label(
            transcript
                .messages
                .get("chat-plan-done", [("count", count.clone().into())]),
        )
        .aria_expanded(details)
        .cursor_pointer()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(gpui::rgb(StepState::Done.ink()))
        .child(tr("chat-plan"))
        .child(
            div()
                .font_weight(gpui::FontWeight::NORMAL)
                .text_xs()
                .text_color(gpui::rgb(theme::text_muted()))
                .child(count),
        )
        .child(motion::chevron(
            SharedString::from(format!("plan-chevron-{}", item.id)),
            details,
            px(14.),
            theme::text_muted(),
        ))
        .hover_bg(theme::overlay_hover())
        .on_click(move |_event, _window, cx: &mut gpui::App| {
            chat.update(cx, |chat, cx| chat.toggle_tool(&item_id, cx))
                .ok();
        });
    let rows = details.then(|| {
        revealed(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(plan.iter().map(render_plan_row)),
            transcript.reveal,
        )
        .into_any_element()
    });
    Some(step::step(
        "check",
        StepState::Done,
        transcript.rail,
        header,
        rows,
    ))
}

/// One row of the subagent card: what the subagent was asked to do, the
/// tool it is running now, and how long it has worked. An external agent's
/// row also carries a Stop control.
pub(super) fn render_subagent_row(
    subagent: &ActiveSubagent,
    now: std::time::Instant,
    on_stop: Option<StopHandler>,
) -> Div {
    let elapsed = now.saturating_duration_since(subagent.started);
    let mut row = div()
        .flex()
        .items_center()
        .gap_2()
        .child(spinner(&subagent.id, px(12.), theme::status_running()))
        .child(
            div()
                .flex_none()
                .max_w(px(260.))
                .text_sm()
                .text_color(gpui::rgb(theme::text_primary()))
                .truncate()
                .child(subagent.task.clone()),
        );
    if let Some(external) = &subagent.external {
        let badge = match &external.model {
            Some(model) => format!("{} · {model}", external.agent_id),
            None => external.provider.clone(),
        };
        row = row.child(
            div()
                .flex_none()
                .text_xs()
                .text_color(gpui::rgb(theme::text_muted()))
                .child(badge),
        );
    }
    if subagent.background {
        row = row.child(
            div()
                .flex_none()
                .text_xs()
                .text_color(gpui::rgb(theme::text_muted()))
                .child(tr("chat-background")),
        );
    }
    let row = row
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(gpui::rgb(theme::text_secondary()))
                .truncate()
                .child(
                    subagent
                        .activity
                        .clone()
                        .unwrap_or_else(|| tr("chat-starting-agent")),
                ),
        )
        .child(
            div()
                .flex_none()
                .text_xs()
                .text_color(gpui::rgb(theme::text_muted()))
                .child(format_subagent_elapsed(elapsed)),
        );
    let Some(on_stop) = on_stop else {
        return row;
    };
    row.child(
        div()
            .id(SharedString::from(format!("subagent-stop-{}", subagent.id)))
            .flex_none()
            .px_2()
            .py_0p5()
            .rounded(theme::RADIUS_SM)
            .border_1()
            .border_color(gpui::rgb(theme::border_subtle()))
            .text_xs()
            .text_color(gpui::rgb(theme::text_secondary()))
            .cursor_pointer()
            .hover(|style| style.border_color(gpui::rgb(theme::border())))
            .on_click(on_stop)
            .child(tr("chat-stop")),
    )
}

/// `m:ss` while a subagent is under an hour, `h:mm:ss` after that.
pub(super) fn format_subagent_elapsed(elapsed: std::time::Duration) -> String {
    let seconds = elapsed.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, (seconds / 60) % 60, seconds % 60);
    if hours == 0 {
        format!("{minutes}:{seconds:02}")
    } else {
        format!("{hours}:{minutes:02}:{seconds:02}")
    }
}

pub(super) fn render_plan_row(entry: &PlanEntry) -> Div {
    let completed = entry.status == PlanStatus::Completed;
    let checkbox = div()
        .flex_none()
        .size(px(14.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .border_1()
        .map(|checkbox| match entry.status {
            PlanStatus::Completed => checkbox
                .border_color(gpui::rgb(theme::status_success()))
                .bg(gpui::rgb(theme::status_success()))
                .child(icon("check", px(11.), theme::on_accent())),
            PlanStatus::InProgress => checkbox
                .border_color(gpui::rgb(theme::status_running()))
                .child(
                    div()
                        .size(px(6.))
                        .rounded(px(1.))
                        .bg(gpui::rgb(theme::status_running())),
                ),
            PlanStatus::Pending => checkbox.border_color(gpui::rgb(theme::text_muted())),
        });
    div().flex().items_center().gap_2().child(checkbox).child(
        div()
            .text_sm()
            .text_color(gpui::rgb(if completed {
                theme::text_muted()
            } else {
                theme::text_primary()
            }))
            .when(completed, |text| text.line_through())
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .child(entry.content.clone()),
    )
}

/// Whether this is the first-party tool whose input is an edit or write.
/// Host-owned labels identify tools; coincidentally similar MCP payloads
/// must not become local file changes. Unknown labels retain raw fallback.
pub(super) fn changed_path(item: &AgentTimelineItem) -> Option<&str> {
    let label = item.label.as_ref().filter(|label| label.kind == "tool")?;
    let input = item.input.as_ref()?.as_object()?;
    match label.name.as_deref() {
        Some("edit") => input.get("path")?.as_str(),
        Some("write")
            if input
                .get("content")
                .is_some_and(serde_json::Value::is_string) =>
        {
            input.get("path")?.as_str()
        }
        _ => None,
    }
}

/// Visit every edit form accepted by EditTool::prepare_arguments, including
/// its JSON-string/single-object `edits` forms and legacy top-level pair.
fn for_each_edit(input: &serde_json::Value, mut visit: impl FnMut(&str, &str)) {
    fn one(value: &serde_json::Value, visit: &mut impl FnMut(&str, &str)) {
        // EditParams accepts camelCase entries only. A malformed object is
        // discarded on the top-level fallback, including when JSON-encoded.
        if let Some(old) = value.get("oldText").and_then(serde_json::Value::as_str)
            && let Some(new) = value.get("newText").and_then(serde_json::Value::as_str)
        {
            visit(old, new);
        }
    }
    fn edits(value: &serde_json::Value, visit: &mut impl FnMut(&str, &str)) {
        match value {
            serde_json::Value::Array(edits) => edits.iter().for_each(|edit| one(edit, visit)),
            serde_json::Value::Object(_) => one(value, visit),
            _ => {}
        }
    }
    if let Some(raw_edits) = input.get("edits") {
        if let Some(encoded) = raw_edits.as_str() {
            if let Ok(decoded) = serde_json::from_str::<serde_json::Value>(encoded) {
                edits(&decoded, &mut visit);
            }
        } else {
            edits(raw_edits, &mut visit);
        }
    }
    // The host appends this pair to `edits`, rather than choosing one or
    // the other. It also falls back to an empty edit list, so the pair can
    // be valid even beside an absent, null or malformed `edits` value.
    if let (Some(old), Some(new)) = (
        input.get("oldText").and_then(serde_json::Value::as_str),
        input.get("newText").and_then(serde_json::Value::as_str),
    ) {
        visit(old, new);
    }
}

/// +/- lines of an edit or write tool input, stopping at the display cap.
pub(super) fn diff_lines_for(item: &AgentTimelineItem) -> Vec<(char, SharedString)> {
    let mut lines: Vec<(char, SharedString)> = Vec::new();
    let Some(path) = changed_path(item) else {
        return lines;
    };
    let input = item.input.as_ref().expect("changed_path has an input");
    let push = |lines: &mut Vec<(char, SharedString)>, sign: char, text: &str| {
        for line in text.lines() {
            if lines.len() >= MAX_DIFF_LINES {
                return false;
            }
            lines.push((sign, SharedString::from(line.to_string())));
        }
        true
    };
    push(&mut lines, ' ', path);
    if item
        .label
        .as_ref()
        .is_some_and(|label| label.name.as_deref() == Some("edit"))
    {
        let mut full = false;
        for_each_edit(input, |old, new| {
            if full {
                return;
            }
            full = !push(&mut lines, '-', old) || !push(&mut lines, '+', new);
        });
    } else if let Some(content) = input.get("content").and_then(|value| value.as_str()) {
        push(&mut lines, '+', content);
    }
    lines
}

/// How many lines an edit or write adds and removes, counted from the
/// whole input. `diff_lines_for` stops at the display cap; this does not.
pub(super) fn diff_counts(item: &AgentTimelineItem) -> (usize, usize) {
    if changed_path(item).is_none() {
        return (0, 0);
    }
    let input = item.input.as_ref().expect("changed_path has an input");
    let (mut added, mut removed) = (0, 0);
    if item
        .label
        .as_ref()
        .is_some_and(|label| label.name.as_deref() == Some("edit"))
    {
        for_each_edit(input, |old, new| {
            removed += old.lines().count();
            added += new.lines().count();
        });
    } else if let Some(content) = input.get("content").and_then(|value| value.as_str()) {
        added = content.lines().count();
    }
    (added, removed)
}

/// The +/- lines of an edit or write, coloured, in the box a step's
/// details show them in.
fn render_diff(lines: &[(char, SharedString)]) -> Option<Div> {
    if lines.is_empty() {
        return None;
    }
    Some(
        diff_rows(lines)
            .mt_1()
            .map(|diff| theme::plate(diff, theme::RADIUS_SM))
            .bg(gpui::rgb(theme::bg_code_block()))
            .shadow(theme::relief(theme::Part::Code))
            .border_1()
            .border_color(gpui::rgb(theme::border_subtle())),
    )
}

/// One row per +/- line, each clipped to the width it has.
pub(super) fn diff_rows(lines: &[(char, SharedString)]) -> Div {
    let mut diff = div().flex().flex_col().overflow_x_hidden();
    for (sign, line) in lines {
        let color = match sign {
            '+' => theme::status_success(),
            '-' => theme::status_error(),
            _ => theme::text_secondary(),
        };
        diff = diff.child(
            div()
                .flex()
                .gap_1()
                .px_2()
                .text_xs()
                .font_family(crate::assets::FONT_MONO)
                .child(
                    div()
                        .w(gpui::px(10.))
                        .text_color(gpui::rgb(color))
                        .child(sign.to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(gpui::rgb(color))
                        .line_clamp(1)
                        .text_ellipsis()
                        .child(line.clone()),
                ),
        );
    }
    diff
}

/// Title shown before the model summary arrives: just the tool label from
/// the timeline's descriptive title ("Terminal: cargo test" -> "Terminal").
/// The labels mirror `friendly_tool_label` in the agent's timeline
/// projection; titles built any other way (generated titles, skill loads)
/// are kept as-is.
pub(super) fn tool_label_title(title: &str) -> &str {
    const LABELS: &[&str] = &[
        "Terminal",
        "Python",
        "Editor",
        "Web Search",
        "Read file",
        "Write file",
        "List files",
        "Find files",
        "Search",
    ];
    match title.split_once(": ") {
        Some((label, _)) if LABELS.contains(&label) => label,
        _ => title,
    }
}

/// A tool call as a step. `diff`: an edit or write, whose details also
/// show its replacements as a coloured diff.
fn render_tool(
    item: &AgentTimelineItem,
    revision: u64,
    details: bool,
    diff: bool,
    transcript: &TranscriptCtx,
) -> Div {
    // What the user was asked about the call says more than its status: a
    // call that waits is not running, and one the user refused did not
    // fail on its own.
    let state = step::state(item.status.as_deref(), transcript.asked);
    let item_id = item.id.clone();
    let chat = transcript.chat.clone();
    let derived = transcript.derived.get(item, revision);
    // An external agent's row draws its own activity; a summary asked
    // when its call started would hide what it did.
    let summary = (!has_external_agent_activity(item))
        .then(|| transcript.tool_summaries.get(&item.id).cloned())
        .flatten();
    // The model summary stands in for the title; until it lands, the
    // tool's name does ("Terminal"). Either leaves what the call acts on
    // to the chip beside it.
    let named =
        summary.or_else(|| crate::ui::timeline_labels::tool_name(item, transcript.messages));
    let acted_on = named.as_ref().and(derived.acted_on.clone());
    let title = named.unwrap_or_else(|| {
        if let Some(title) = crate::ui::timeline_labels::title(item, transcript.messages) {
            return title;
        }
        let raw = item.title.as_deref().unwrap_or(&item.item_type);
        SharedString::from(tool_label_title(raw).to_string())
    });
    // Only the header toggles, so the details under it can be read and
    // selected without folding them.
    let header = step::step_header(SharedString::from(format!("tool-toggle-{item_id}")))
        .role(gpui::Role::DisclosureTriangle)
        .aria_label(title.clone())
        .aria_expanded(details)
        .cursor_pointer()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(gpui::rgb(state.ink()))
        .child(
            div()
                // The summary is prose: it takes the row's width before
                // it ellipsizes at the row's end. Without min_w_0 the
                // flex item would not shrink and would push the rest out.
                .min_w_0()
                .truncate()
                .debug_selector(|| "tool-title".to_string())
                .child(title),
        )
        .children(acted_on.map(step::chip))
        // Counted from the call's input: true only once the edit landed.
        .children(
            derived
                .changed
                .as_ref()
                .filter(|_| state == StepState::Done)
                .map(step::changed),
        )
        .children(step_outcome(
            state,
            transcript.asked == Some(step::Asked::Allowed),
        ))
        .child(motion::chevron(
            SharedString::from(format!("tool-chevron-{}", item.id)),
            details,
            px(14.),
            theme::text_muted(),
        ))
        .hover_bg(theme::overlay_hover())
        .on_click(move |_event, _window, cx: &mut gpui::App| {
            chat.update(cx, |chat, cx| {
                chat.toggle_tool(&item_id, cx);
            })
            .ok();
        });
    // Open: the call's arguments and its raw output. The summary is made
    // from the input alone, so it never stands in for the output.
    let body = details.then(|| {
        if let Some(activity) = &derived.external_agent {
            return render_external_agent_activity(item, revision, activity, transcript);
        }
        let mut payload = div().flex().flex_col().gap_1();
        if let Some(input) = &derived.input_line {
            payload = payload.child(
                div()
                    .text_xs()
                    .text_color(gpui::rgb(theme::text_muted()))
                    .font_family(crate::assets::FONT_MONO)
                    .overflow_x_hidden()
                    .child(gpui::text!(
                        id = SharedString::from(format!("tool-input-{}", item.id)),
                        input.clone()
                    )),
            );
        }
        if let Some(output) = &derived.output_text {
            payload = payload.child(
                typography::chat_reading(div())
                    .mt_1()
                    .w_full()
                    .text_color(gpui::rgb(theme::text_secondary()))
                    .child(markdown::render_with(
                        &transcript.markdown_cache.get(
                            &item.id,
                            MarkdownKind::ToolOutput,
                            revision,
                            output,
                        ),
                        &readable_ctx(transcript.render),
                    )),
            );
        }
        payload.children(diff.then(|| render_diff(&derived.diff_lines)).flatten())
    });
    step::step(
        step::tool_icon(item),
        state,
        transcript.rail,
        header,
        body.map(|body| revealed(body, transcript.reveal).into_any_element()),
    )
    .debug_selector(|| "tool-card".to_string())
}

/// Keep a card's output out of the shared selection, which would treat its
/// clicks as a text drag, but give it the ordinals that put it in the
/// accessibility tree.
fn readable_ctx(ctx: &RenderCtx) -> RenderCtx {
    RenderCtx {
        base_ordinal: ctx.base_ordinal,
        ..RenderCtx::default()
    }
}

/// Readable form of the call arguments: one `key: value` line per
/// field, strings shown as-is, nested values as pretty JSON.
pub(super) fn tool_input_line(item: &AgentTimelineItem) -> Option<String> {
    let value = item.input.as_ref().filter(|value| !value.is_null())?;
    Some(format_tool_input(value))
}

fn format_tool_input(value: &serde_json::Value) -> String {
    use serde_json::Value;
    let scalar = |value: &Value| match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".to_string(),
        Value::Bool(_) | Value::Number(_) => value.to_string(),
        Value::Array(_) | Value::Object(_) => {
            serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
        }
    };
    match value {
        Value::Object(map) if !map.is_empty() => map
            .iter()
            .map(|(key, value)| {
                let text = scalar(value);
                if text.contains('\n') {
                    format!("{key}:\n{text}")
                } else {
                    format!("{key}: {text}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => scalar(value),
    }
}

/// The expanded body of an external agent's row: what it said, ran, and
/// changed, plus its todo list. The payload was parsed once into the
/// derived cache; this only lays it out.
fn render_external_agent_activity(
    item: &AgentTimelineItem,
    revision: u64,
    activity: &ExternalAgentActivity,
    transcript: &TranscriptCtx,
) -> Div {
    let muted = gpui::rgb(theme::text_muted());
    let secondary = gpui::rgb(theme::text_secondary());
    let mut body = div().flex().flex_col().gap_1p5().mt_1();
    let mut meta = match &activity.model {
        Some(model) => format!("{model} · {}", activity.agent_id),
        None => format!("{} · {}", activity.provider, activity.agent_id),
    };
    let is_cancel = item
        .label
        .as_ref()
        .is_some_and(|label| label.kind == "tool" && label.name.as_deref() == Some("agent_cancel"));
    if is_cancel {
        let status = match activity.status.as_str() {
            "cancelled" => Some(tr("chat-status-stopped")),
            "completed" => Some(tr("chat-status-done")),
            "failed" => Some(tr("chat-status-failed")),
            "running" => Some(tr("chat-status-running")),
            "waiting" => Some(tr("chat-status-waiting")),
            _ => None,
        };
        if let Some(status) = status {
            meta.push_str(" · ");
            meta.push_str(&status);
        }
        if let Some(error) = &activity.error {
            meta.push_str(" · ");
            meta.push_str(error);
        }
        return body.child(div().text_xs().text_color(muted).child(meta));
    }
    if let Some(error) = &activity.error {
        meta.push_str(" · ");
        meta.push_str(error);
    }
    if let Some(pending) = &activity.pending_permission {
        meta.push_str(" · ");
        meta.push_str(&transcript.messages.get(
            "chat-external-permission",
            [("action", pending.clone().into())],
        ));
    }
    body = body.child(div().text_xs().text_color(muted).child(meta));
    if !activity.text.trim().is_empty() {
        body = body.child(div().w_full().text_sm().text_color(secondary).child(
            markdown::render_with(
                &transcript.markdown_cache.get(
                    &item.id,
                    MarkdownKind::ToolOutput,
                    revision,
                    &activity.text,
                ),
                &readable_ctx(transcript.render),
            ),
        ));
    }
    if !activity.refusals.is_empty() || !activity.declined.is_empty() {
        body = body.child(
            div()
                .id(SharedString::from(format!("not-approved-{}", item.id)))
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(gpui::text!(tr("chat-external-not-approved"))),
                )
                .children(
                    activity_refusal_labels(activity, transcript.messages)
                        .enumerate()
                        .map(|(index, detail)| {
                            div().text_xs().text_color(secondary).child(gpui::text!(
                                id = SharedString::from(format!("refusal-{index}")),
                                detail
                            ))
                        }),
                ),
        );
    }
    if !activity.commands.is_empty() {
        let mut list = div().flex().flex_col().gap_0p5();
        for command in &activity.commands {
            let (label, color) = match command.status.as_str() {
                "running" => (tr("chat-status-running"), theme::status_running()),
                "failed" => (tr("chat-status-failed"), theme::status_error()),
                _ => (tr("chat-status-done"), theme::status_success()),
            };
            let exit = command
                .exit_code
                .map(|code| {
                    transcript
                        .messages
                        .get("chat-command-exit", [("code", code.into())])
                        .to_string()
                })
                .unwrap_or_default();
            list = list.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(div().text_xs().text_color(gpui::rgb(color)).child(label))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(secondary)
                            .font_family(crate::assets::FONT_MONO)
                            .truncate()
                            .child(format!("{}{exit}", command.command)),
                    ),
            );
        }
        body = body
            .child(div().text_xs().text_color(muted).child(tr("chat-commands")))
            .child(list);
    }
    if !activity.file_changes.is_empty() {
        let mut list = div().flex().flex_col().gap_0p5();
        for change in &activity.file_changes {
            list = list.child(
                div()
                    .text_xs()
                    .text_color(secondary)
                    .font_family(crate::assets::FONT_MONO)
                    .truncate()
                    .child(format!("{} {}", change.kind, change.path)),
            );
        }
        body = body
            .child(div().text_xs().text_color(muted).child(tr("chat-files")))
            .child(list);
    }
    if !activity.todos.is_empty() {
        let mut list = div().flex().flex_col().gap_0p5();
        for todo in &activity.todos {
            list = list.child(render_plan_row(&PlanEntry {
                content: todo.text.clone().into(),
                status: if todo.completed {
                    PlanStatus::Completed
                } else {
                    PlanStatus::Pending
                },
            }));
        }
        body = body
            .child(div().text_xs().text_color(muted).child(tr("chat-plan")))
            .child(list);
    }
    body
}

fn activity_refusal_labels<'a>(
    activity: &'a ExternalAgentActivity,
    messages: &'a MessageCache,
) -> impl Iterator<Item = SharedString> + 'a {
    let legacy = if activity.refusals.is_empty() {
        activity.declined.as_slice()
    } else {
        &[]
    };
    activity
        .refusals
        .iter()
        .map(|refusal| refusal_text(refusal, messages))
        .chain(legacy.iter().cloned().map(SharedString::from))
}

fn refusal_text(refusal: &ActivityRefusal, messages: &MessageCache) -> SharedString {
    let action = || refusal.action.clone().into();
    match (refusal.kind, &refusal.note) {
        (ActivityRefusalKind::Declined, Some(note)) => messages.get(
            "chat-external-declined-with-note",
            [("action", action()), ("note", note.clone().into())],
        ),
        (ActivityRefusalKind::Declined, None) => {
            messages.get("chat-external-declined", [("action", action())])
        }
        (ActivityRefusalKind::NoInterface, _) => messages.get(
            "chat-external-no-approval-interface",
            [("action", action())],
        ),
        (ActivityRefusalKind::ModeChange, _) => tr("chat-external-mode-change-refused"),
    }
}

/// Extract readable text from a tool output for markdown rendering.
pub(super) fn tool_output_markdown(item: &AgentTimelineItem) -> Option<String> {
    let value = item.output.as_ref().filter(|value| !value.is_null())?;
    let text = extract_output_text(value)?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn extract_output_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Object(map) => {
            // Common tool result shapes: {"text": ...}, {"stdout": ...},
            // {"content": [{"type": "text", "text": ...}, ...]}.
            for key in ["text", "stdout", "stderr", "output"] {
                if let Some(inner) = map.get(key)
                    && let Some(text) = extract_output_text(inner)
                {
                    return Some(text);
                }
            }
            if let Some(serde_json::Value::Array(items)) = map.get("content") {
                let mut joined = String::new();
                for entry in items {
                    if let Some(text) = entry.get("text").and_then(|t| t.as_str()) {
                        joined.push_str(text);
                        joined.push('\n');
                    }
                }
                if !joined.is_empty() {
                    return Some(joined);
                }
            }
            None
        }
        _ => None,
    }
}

/// Both visible error copy and accessibility text use this presentation layer.
/// Raw body fields still drive protocol/usage-limit behavior below.
pub(super) fn error_presentation(
    item: &AgentTimelineItem,
    local: &std::collections::HashMap<String, crate::ui::i18n::UiText>,
    messages: &crate::ui::i18n::MessageCache,
) -> (Option<SharedString>, Option<SharedString>) {
    if let Some(body) = local.get(&item.id) {
        return (Some(tr("chat-send-failed-heading")), Some(body.resolve()));
    }
    (
        super::super::timeline_labels::title(item, messages)
            .or_else(|| item.title.clone().map(Into::into)),
        super::super::timeline_labels::body(item, messages)
            .or_else(|| item.text.clone().map(Into::into)),
    )
}

fn render_error(item: &AgentTimelineItem, transcript: &TranscriptCtx) -> Div {
    if is_usage_limit(item) {
        return render_usage_marker();
    }
    let text = error_presentation(item, transcript.local_error_text, transcript.messages)
        .1
        .map(|text| text.to_string())
        .or_else(|| item.title.clone())
        .unwrap_or_default();
    if text.trim().is_empty() {
        return div();
    }
    widgets::banner(widgets::Tone::Error, gpui::text!(text))
}

/// Whether an error row is Maple's out-of-usage refusal. Rows stored
/// before error labels existed carry only the fixed message.
pub(super) fn is_usage_limit(item: &AgentTimelineItem) -> bool {
    item.item_type == "error"
        && (item
            .label
            .as_ref()
            .is_some_and(|label| label.kind == "error-usage")
            || item
                .text
                .as_deref()
                .is_some_and(|text| text.contains(USAGE_LIMIT_MESSAGE)))
}

/// An out-of-usage turn leaves a quiet one-line marker in the history;
/// the way out (Billing) is offered by the composer, where the next
/// message would go. The row's alert role still announces the full text.
fn render_usage_marker() -> Div {
    div()
        .flex()
        .items_center()
        .gap_2p5()
        .py_1()
        .text_sm()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(gpui::rgb(theme::text_muted()))
        .child(icon("gauge", px(15.), theme::status_error()))
        .child(gpui::text!(tr("runtime-timeline-error-usage")))
        .child(
            div()
                .flex_1()
                .h(px(1.))
                .bg(gpui::rgb(theme::border_subtle())),
        )
}

/// The row for an MCP elicitation ("Input requested"). It has no answer
/// path yet; the row shows whether the turn settled it.
fn render_permission_row(item: &AgentTimelineItem) -> Div {
    let title = item
        .title
        .clone()
        .unwrap_or_else(|| tr("chat-input-requested").to_string());
    let status = match item.status.as_deref() {
        Some("completed") => (tr("chat-status-allowed"), theme::status_success()),
        Some("denied") | Some("cancelled") => (tr("chat-status-denied"), theme::text_muted()),
        _ => (tr("chat-status-waiting"), theme::status_warning()),
    };
    div()
        .flex()
        .gap_2()
        .items_center()
        .px_3()
        .py_2()
        .map(|card| theme::plate(card, theme::RADIUS_SM))
        .bg(gpui::rgb(theme::permission_fill()))
        .shadow(theme::relief(theme::Part::Card))
        .border_1()
        .border_color(gpui::rgb(theme::permission_border()))
        .child(
            div()
                .text_sm()
                .text_color(gpui::rgb(theme::text_primary()))
                .child(gpui::text!(
                    id = SharedString::from(format!("permission-title-{}", item.id)),
                    title
                )),
        )
        .child(
            div()
                .text_xs()
                .text_color(gpui::rgb(status.1))
                .child(gpui::text!(
                    id = SharedString::from(format!("permission-status-{}", item.id)),
                    status.0
                )),
        )
}

fn render_system(item: &AgentTimelineItem, transcript: &TranscriptCtx) -> Div {
    let text = crate::ui::timeline_labels::body(item, transcript.messages)
        .or_else(|| item.text.clone().map(SharedString::from))
        .or_else(|| crate::ui::timeline_labels::title(item, transcript.messages))
        .or_else(|| item.title.clone().map(SharedString::from))
        .unwrap_or_default();
    if text.trim().is_empty() {
        return div();
    }
    div()
        .text_sm()
        .text_color(gpui::rgb(theme::text_muted()))
        .child(gpui::text!(
            id = SharedString::from(format!("system-text-{}", item.id)),
            text
        ))
}

/// What an option shows. The answer stays the option's own label: a
/// permission card shows its two options in the interface's language.
pub(super) fn question_option_label(
    entry: &maple_agent::agent::AgentQuestion,
    index: usize,
) -> SharedString {
    match (&entry.permission, index) {
        (Some(_), 0) => tr("chat-permission-allow"),
        (Some(_), _) => tr("chat-permission-deny"),
        (None, _) => entry
            .options
            .get(index)
            .map(|option| SharedString::from(option.label.clone()))
            .unwrap_or_default(),
    }
}

/// A permission request's desktop notification text, in the interface's
/// language: the reason, then the call as the card shows it.
pub(super) fn permission_notification_body(
    prompt: &maple_agent::agent::AgentPermissionPrompt,
) -> String {
    format!(
        "{}\n{}",
        tr(permission_reason_key(prompt.reason)),
        prompt.action
    )
    .chars()
    .take(140)
    .collect()
}

pub(super) fn permission_card_label(
    prompt: &maple_agent::agent::AgentPermissionPrompt,
    messages: &MessageCache,
) -> SharedString {
    match &prompt.subagent {
        Some(subagent) => messages.get(
            "chat-subagent-permission-label",
            [("agent", subagent.name.clone().into())],
        ),
        None => tr("chat-permission-label"),
    }
}

/// The catalog key that words why a tool call needs the user.
pub(super) fn permission_reason_key(reason: AgentPermissionReason) -> &'static str {
    match reason {
        AgentPermissionReason::Secrets => "chat-permission-reason-secrets",
        AgentPermissionReason::SecretsLeaving => "chat-permission-reason-secrets-leaving",
        AgentPermissionReason::SendsOut => "chat-permission-reason-sends-out",
        AgentPermissionReason::RemoteCode => "chat-permission-reason-remote-code",
        AgentPermissionReason::RewritesHistory => "chat-permission-reason-rewrites-history",
        AgentPermissionReason::DiscardsWork => "chat-permission-reason-discards-work",
        AgentPermissionReason::DisablesSafeguards => "chat-permission-reason-disables-safeguards",
        AgentPermissionReason::Destructive => "chat-permission-reason-destructive",
        AgentPermissionReason::ChangesProject => "chat-permission-reason-changes-project",
        AgentPermissionReason::ChangesOutsideProject => {
            "chat-permission-reason-changes-outside-project"
        }
        AgentPermissionReason::Uncertain => "chat-permission-reason-uncertain",
        AgentPermissionReason::Unavailable => "chat-permission-reason-unavailable",
        AgentPermissionReason::TooLong => "chat-permission-reason-too-long",
    }
}

/// The mode a permission request came from, which its card names: the one
/// its call was judged in, which the task may have left while the request
/// waits. A host that does not say leaves it unnamed: the mode in force now
/// may not be the one that asked.
pub(super) fn asking_mode(
    permission: &maple_agent::agent::AgentPermissionPrompt,
) -> Option<maple_agent::agent::AgentPermissionMode> {
    permission.mode
}

/// The card for a question or a permission request. Every kind keeps the
/// same three parts at every width: the line that names it and folds the
/// card, the body, and a footer of actions. Nothing moves beside anything
/// else as the window narrows; text only wraps inside its own part.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_question_card(
    question: &crate::backend::PendingQuestion,
    step: usize,
    collapsed: bool,
    input: Option<Entity<TextInput>>,
    selected: &HashMap<usize, QuestionSelection>,
    key_labels: &[SharedString],
    messages: &MessageCache,
    cx: &mut Context<ChatScreen>,
) -> Div {
    const LINE: gpui::Pixels = px(20.);
    // A row's leading slot: a circle on a single choice, a box on a
    // multi-select. The chevron and the free-form row's pencil share it.
    let lead = || div().flex_none().h(LINE).flex().items_center();
    let mut card = div()
        .debug_selector(|| "question-card".to_string())
        // Like the composer, the card keeps its own wheel; the space
        // beside it scrolls the transcript.
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .my_3()
        .w_full()
        .rounded(theme::RADIUS_MD)
        .bg(gpui::rgb(theme::bg_elevated()))
        .border_1()
        .border_color(gpui::rgb(theme::border()))
        .flex()
        .flex_col();
    let step = step.min(question.questions.len().saturating_sub(1));
    let entry = question.questions.get(step);
    let permission = entry.and_then(|entry| entry.permission.as_ref());
    // A request comes from the task's mode: the footer says which one
    // asked. Full access never asks, so it has nothing to say.
    let mode_hint = match permission.and_then(asking_mode) {
        Some(maple_agent::agent::AgentPermissionMode::ReadOnly) => Some(tr("chat-mode-read-only")),
        Some(maple_agent::agent::AgentPermissionMode::Auto) => Some(tr("chat-mode-auto")),
        Some(maple_agent::agent::AgentPermissionMode::FullAccess) | None => None,
    }
    .map(|mode| {
        messages.get(
            "chat-permission-mode-hint",
            [("mode", mode.to_string().into())],
        )
    });
    let card_label = permission.map_or_else(
        || tr("chat-question-label"),
        |prompt| permission_card_label(prompt, messages),
    );
    // The line names the question itself, so the card needs no title row
    // above it. Permission requests use the label, including the requester.
    let title = match entry {
        Some(entry) if permission.is_none() => {
            if entry.question.trim().is_empty() {
                SharedString::from(entry.header.clone())
            } else {
                SharedString::from(entry.question.clone())
            }
        }
        _ => card_label.clone(),
    };
    // Folding works like the Plan card: the line stays, naming the
    // question, so the transcript above can be read before answering.
    let header = div()
        .id("question-card-header")
        .debug_selector(|| "question-card-header".to_string())
        .role(gpui::Role::DisclosureTriangle)
        .aria_label(card_label)
        .aria_expanded(!collapsed)
        .flex()
        .items_start()
        .gap_2()
        .min_w_0()
        .px_1p5()
        .py_1()
        .rounded(theme::RADIUS_SM)
        .cursor_pointer()
        .hover_bg(theme::overlay_hover())
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.toggle_question_collapsed(cx);
        }))
        .child(lead().child(motion::chevron(
            "question-card-chevron",
            !collapsed,
            px(14.),
            theme::text_secondary(),
        )))
        .child(
            div()
                .min_w_0()
                .text_sm()
                .line_height(LINE)
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(gpui::rgb(theme::text_heading()))
                .map(|title| match (collapsed, permission.is_some()) {
                    // Folded, a permission line gives its room to the call.
                    (true, true) => title.flex_none(),
                    (true, false) => title.flex_1().truncate(),
                    (false, _) => title.flex_1(),
                })
                .child(gpui::text!(title)),
        )
        .when_some(permission.filter(|_| collapsed), |header, prompt| {
            header.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .line_height(LINE)
                    .font_family(crate::assets::FONT_MONO)
                    .text_xs()
                    .text_color(gpui::rgb(theme::text_muted()))
                    .child(prompt.action.clone()),
            )
        })
        .when(question.questions.len() > 1, |header| {
            header.child(
                div()
                    .flex_none()
                    .line_height(LINE)
                    .text_xs()
                    .text_color(gpui::rgb(theme::text_muted()))
                    .child(messages.get(
                        "chat-question-position",
                        [
                            ("position", (step + 1).into()),
                            ("count", question.questions.len().into()),
                        ],
                    )),
            )
        });
    card = card.child(
        div()
            .p_1p5()
            .when(!collapsed, |top| top.pb_0p5())
            .child(header),
    );
    let Some(entry) = entry.filter(|_| !collapsed) else {
        return card;
    };
    let question_index = step;
    let has_more = step + 1 < question.questions.len();
    let selection = selected.get(&question_index);
    let mut body = div().px_1p5().pb_1p5().flex().flex_col().gap_px();
    if let Some(prompt) = permission {
        body = body.child(
            div()
                .px_1p5()
                .pb_1()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .text_sm()
                        .line_height(LINE)
                        .text_color(gpui::rgb(theme::text_secondary()))
                        .child(gpui::text!(tr(permission_reason_key(prompt.reason)))),
                )
                .child(
                    div()
                        .id("permission-action")
                        .debug_selector(|| "permission-action".to_string())
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .px_2()
                        .py_1p5()
                        .rounded(theme::RADIUS_SM)
                        .bg(gpui::rgb(theme::bg_sidebar_pill()))
                        .flex()
                        .items_start()
                        .gap_2()
                        .font_family(crate::assets::FONT_MONO)
                        .text_xs()
                        .text_color(gpui::rgb(theme::text_primary()))
                        // The icon of the tool that would run, as on its
                        // step in the transcript.
                        .child(
                            div()
                                .debug_selector(|| "permission-tool".to_string())
                                .flex_none()
                                .mt(px(2.))
                                .child(icon(
                                    step::icon_for_tool(Some(&prompt.tool)),
                                    px(13.),
                                    theme::text_muted(),
                                )),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(gpui::text!(prompt.action.clone())),
                        ),
                ),
        );
    } else {
        for (option_index, option) in entry.options.iter().enumerate() {
            let is_picked = selection.is_some_and(|s| s.picked.contains(&option_index));
            let is_cursor = selection.is_some_and(|s| s.cursor == Some(option_index));
            let key = key_labels
                .get(option_index)
                .filter(|label| !label.is_empty())
                .cloned();
            let label = question_option_label(entry, option_index);
            // flex_1 is load-bearing: without it the row squeezes this
            // block to a character wide and the label wraps vertically.
            let label_element = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_sm()
                        .line_height(LINE)
                        .text_color(gpui::rgb(theme::text_primary()))
                        .child(gpui::text!(label)),
                )
                .when(!option.description.is_empty(), |text| {
                    text.child(
                        div()
                            .text_xs()
                            .text_color(gpui::rgb(theme::text_muted()))
                            .child(option.description.clone()),
                    )
                });
            // A single choice answers on the click, so the only row it
            // marks is the one the keyboard is on.
            let marked = if entry.multi_select {
                is_cursor
            } else {
                is_picked
            };
            let row = div()
                .id(gpui::SharedString::from(format!(
                    "question-option-{question_index}-{option_index}"
                )))
                // A row is pressed like a button, so it is one to
                // accessibility too; its label names it.
                .role(gpui::Role::Button)
                .flex()
                .items_start()
                .gap_2()
                .px_1p5()
                .py_1()
                .rounded(theme::RADIUS_SM)
                .when(marked, |row| {
                    row.bg(gpui::rgb(theme::bg_sidebar_row_hover()))
                })
                .hover_bg(gpui::rgb(theme::bg_sidebar_row_hover()))
                .hover(|style| style.cursor_pointer())
                .on_click({
                    cx.listener(move |this, _event, _window, cx| {
                        this.toggle_question_option(question_index, option_index, cx);
                    })
                });
            // Both kinds read the same way: the mark, the option, its key.
            // The mark's shape says which kind it is, as on any form.
            let mark = div()
                .size(px(14.))
                .border_1()
                .border_color(gpui::rgb(if is_picked {
                    theme::accent()
                } else {
                    theme::text_faint()
                }))
                .map(|mark| {
                    if entry.multi_select {
                        mark.rounded(px(4.))
                            .when(is_picked, |mark| mark.bg(gpui::rgb(theme::accent())))
                    } else {
                        mark.rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(is_picked, |mark| {
                                mark.child(
                                    div()
                                        .size(px(6.))
                                        .rounded_full()
                                        .bg(gpui::rgb(theme::accent())),
                                )
                            })
                    }
                });
            body = body.child(
                row.child(lead().child(mark))
                    .child(label_element)
                    .when_some(key, |row, key| {
                        row.child(lead().child(widgets::keycap(key)))
                    }),
            );
        }
    }
    // The free-form answer is the card's last row: it stands in for a
    // question without a picked option, rides along as a note when an
    // option is picked too, and says why on a denied permission.
    if let Some(input) = input {
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_1p5()
                .py_1()
                .rounded(theme::RADIUS_SM)
                .child(lead().w(px(14.)).justify_center().child(icon(
                    "pencil",
                    px(13.),
                    theme::text_muted(),
                )))
                .child(div().flex_1().min_w_0().child(input))
                .when(!entry.multi_select, |row| {
                    // Enter in the field sends what is typed; the key is
                    // also the way to do it by pointer.
                    row.child(
                        div()
                            .id("question-submit")
                            .role(gpui::Role::Button)
                            .aria_label(if has_more {
                                tr("chat-next")
                            } else {
                                tr("chat-answer")
                            })
                            .flex_none()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.submit_question(cx);
                            }))
                            .child(widgets::keycap("↵")),
                    )
                }),
        );
    }
    card = card.child(body);
    let mut footer = div()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py_1p5()
        .border_t_1()
        .border_color(gpui::rgb(theme::border_subtle()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(gpui::rgb(theme::text_muted()))
                .when(entry.multi_select, |hint| {
                    hint.child(if has_more {
                        tr("chat-question-next-hint")
                    } else {
                        tr("chat-question-answer-hint")
                    })
                })
                .when_some(permission.and(mode_hint), |hint, text| {
                    let named = text.clone();
                    hint.debug_selector(move || format!("question-card-mode-hint: {named}"))
                        .child(gpui::text!(text))
                }),
        )
        .child(
            div()
                .id("question-skip")
                .role(gpui::Role::Button)
                .flex_none()
                .flex()
                .items_center()
                .gap_1p5()
                .px_1p5()
                .py_0p5()
                .rounded(theme::RADIUS_SM)
                .text_xs()
                .text_color(gpui::rgb(theme::text_muted()))
                .hover(|style| {
                    style
                        .text_color(gpui::rgb(theme::text_secondary()))
                        .cursor_pointer()
                })
                .hover_bg(theme::overlay_hover())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.skip_question(cx);
                }))
                .child(gpui::text!(tr("chat-skip")))
                .child(widgets::keycap("esc")),
        );
    let footer_button =
        |button: motion::HoverBackground| button.flex_none().px_3().py_1().text_xs();
    if permission.is_some() {
        // Deny and Allow once sit here at every width, never beside the call.
        for (option_index, button) in [
            (1, widgets::secondary_button("question-option-deny")),
            (0, widgets::default_button("question-option-allow")),
        ] {
            footer = footer.child(
                footer_button(button)
                    .debug_selector(move || {
                        format!("question-option-{question_index}-{option_index}")
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.toggle_question_option(question_index, option_index, cx);
                    }))
                    .child(gpui::text!(question_option_label(entry, option_index))),
            );
        }
    } else if entry.multi_select {
        footer = footer.child(
            footer_button(widgets::default_button("question-submit"))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.submit_question(cx);
                }))
                .child(gpui::text!(if has_more {
                    tr("chat-next")
                } else {
                    tr("chat-answer")
                })),
        );
    }
    card.child(footer)
}

#[cfg(test)]
mod refusal_tests {
    use super::*;
    use crate::ui::i18n::{TestLocalizationGuard, apply_preference};

    #[test]
    fn external_refusal_labels_follow_the_active_locale() {
        let _locale = TestLocalizationGuard::enable();
        let refusal = |kind, note: Option<&str>| ActivityRefusal {
            action: "touch denied.txt".into(),
            kind,
            note: note.map(str::to_owned),
        };
        let activity = ExternalAgentActivity {
            declined: vec!["touch denied.txt: the user declined it.".into()],
            refusals: vec![
                refusal(ActivityRefusalKind::Declined, None),
                refusal(ActivityRefusalKind::Declined, Some("later")),
                refusal(ActivityRefusalKind::NoInterface, None),
                refusal(ActivityRefusalKind::ModeChange, None),
            ],
            ..Default::default()
        };
        let messages = MessageCache::default();
        apply_preference(Some("en"));
        let labels: Vec<_> = activity_refusal_labels(&activity, &messages)
            .map(|label| label.to_string())
            .collect();
        assert_eq!(
            labels,
            [
                "touch denied.txt — You declined this.",
                "touch denied.txt — You declined this: later",
                "touch denied.txt — No connected app could ask for approval.",
                "Maple kept the agent in the task’s permission mode.",
            ]
        );
        apply_preference(Some("es"));
        let labels: Vec<_> = activity_refusal_labels(&activity, &messages)
            .map(|label| label.to_string())
            .collect();
        assert_eq!(
            labels,
            [
                "touch denied.txt — Rechazaste esta acción.",
                "touch denied.txt — Rechazaste esta acción: later",
                "touch denied.txt — Ninguna aplicación conectada pudo pedirte permiso.",
                "Maple mantuvo al agente en el modo de permisos de la tarea.",
            ]
        );
    }

    #[test]
    fn external_refusal_labels_use_saved_text_for_legacy_activity() {
        let activity: ExternalAgentActivity = serde_json::from_value(serde_json::json!({
            "provider": "maple",
            "agentId": "maple-1",
            "status": "completed",
            "text": "",
            "declined": ["touch denied.txt: the user declined it."]
        }))
        .unwrap();
        assert!(activity.refusals.is_empty());
        assert!(
            serde_json::to_value(&activity)
                .unwrap()
                .get("refusals")
                .is_none()
        );
        let messages = MessageCache::default();
        let labels: Vec<_> = activity_refusal_labels(&activity, &messages)
            .map(|label| label.to_string())
            .collect();
        assert_eq!(labels, ["touch denied.txt: the user declined it."]);
    }
}

#[cfg(test)]
mod rewind_button_tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use gpui::{TestAppContext, div, px};

    use super::*;

    struct Host {
        background: Rc<RefCell<gpui::Fill>>,
        opacity: Rc<Cell<f32>>,
    }

    impl gpui::Render for Host {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let group = SharedString::from("rewind-row");
            let button = rewind_message_button("u1", &group, &gpui::WeakEntity::new_invalid())
                .observe_paint(self.background.clone(), self.opacity.clone());
            div()
                .size_full()
                .p(px(40.))
                .child(div().group(group).child(button))
        }
    }

    /// Keyboard focus with the pointer elsewhere shows the button at full
    /// opacity on its own fill, so the ring surrounds a readable label
    /// rather than tinting the whole button.
    #[gpui::test]
    fn keyboard_focus_shows_the_label_on_its_own_fill(cx: &mut TestAppContext) {
        let background = Rc::new(RefCell::new(gpui::Fill::default()));
        let opacity = Rc::new(Cell::new(1.));
        cx.update(|cx| cx.set_reduce_motion(true));
        let (_, cx) = cx.add_window_view(|_, _| Host {
            background: background.clone(),
            opacity: opacity.clone(),
        });
        cx.run_until_parked();
        assert_eq!(opacity.get(), 0., "hidden until hovered or focused");

        // A key press makes focus visible, as Tab does in the app.
        cx.simulate_keystrokes("tab");
        cx.update(|window, cx| window.focus_next(cx));
        cx.run_until_parked();
        assert_eq!(opacity.get(), 1.);
        assert_eq!(
            *background.borrow(),
            gpui::Fill::from(gpui::rgb(theme::bg_sidebar_pill()))
        );
    }
}

#[cfg(test)]
mod motion_tests {
    use std::time::{Duration, Instant};

    use gpui::{Bounds, Context, Pixels, TestAppContext};

    use super::WAITING_ROW_HEIGHT;

    use crate::ui::chat::*;
    use crate::ui::motion;

    fn item(id: &str, item_type: &str, text: Option<&str>) -> AgentTimelineItem {
        AgentTimelineItem {
            call_id: None,
            label: None,
            persisted: None,
            live: None,
            truncated: None,
            revision: 0,
            id: id.to_string(),
            item_type: item_type.to_string(),
            role: None,
            title: None,
            text: text.map(str::to_string),
            status: None,
            input: None,
            output: None,
            created_ms: 0,
            merge: "replace".to_string(),
        }
    }

    fn user_item(id: &str, text: &str) -> AgentTimelineItem {
        AgentTimelineItem {
            role: Some("user".to_string()),
            ..item(id, "message", Some(text))
        }
    }

    fn file_tool(tool: &str, input: serde_json::Value) -> AgentTimelineItem {
        AgentTimelineItem {
            status: Some("completed".into()),
            label: Some(maple_agent::agent::AgentTimelineLabel {
                kind: "tool".into(),
                name: Some(tool.into()),
                detail: None,
            }),
            input: Some(input),
            ..item(tool, "tool", None)
        }
    }

    fn screen(cx: &mut TestAppContext) -> Entity<ChatScreen> {
        cx.executor().allow_parking();
        cx.new(|cx| {
            let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
            let backend = std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            );
            let mut chat = ChatScreen::new_inner_for_test(backend, "user".to_string(), cx);
            chat.selected_session = Some("s1".to_string());
            chat
        })
    }

    /// Pins the motion clock for one test and returns it to the real
    /// clock when the test ends, pass or fail.
    struct Clock(Instant);

    impl Clock {
        fn start() -> Self {
            let start = Instant::now();
            motion::set_test_now(Some(start));
            Self(start)
        }

        fn at(&self, offset: Duration) -> Instant {
            motion::set_test_now(Some(self.0 + offset));
            self.0 + offset
        }
    }

    impl Drop for Clock {
        fn drop(&mut self) {
            motion::set_test_now(None);
        }
    }

    /// Whether any transcript entrance still asks for frames at `now`.
    fn in_flight(
        chat: &Entity<ChatScreen>,
        now: Instant,
        cx: &mut gpui::VisualTestContext,
    ) -> bool {
        chat.update(cx, |chat, _| chat.row_motion.settle(now, false))
    }

    /// The chat pane's middle: the transcript and the slot under it.
    struct PaneHost {
        chat: Entity<ChatScreen>,
    }

    impl Render for PaneHost {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let pane = self.chat.update(cx, |chat, cx| {
                let transcript = chat.render_transcript(window, cx);
                let under = chat.render_under_transcript(window, cx);
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(transcript)
                    .children(under)
            });
            div().w(px(1200.)).h(px(800.)).flex().flex_col().child(pane)
        }
    }

    fn pane(
        cx: &mut TestAppContext,
        rows: usize,
    ) -> (Entity<ChatScreen>, &mut gpui::VisualTestContext) {
        let chat = screen(cx);
        chat.update(cx, |chat, _| {
            chat.replace_timeline(
                (0..rows)
                    .map(|index| item(&format!("h{index}"), "message", Some("Earlier row")))
                    .collect(),
            );
        });
        let (_host, cx) = cx.add_window_view(|_, _| PaneHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        cx.run_until_parked();
        (chat, cx)
    }

    fn redraw(chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext) {
        chat.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    }

    fn bounds(cx: &mut gpui::VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} painted"))
    }

    /// Samples each selector's top at 60 fps through one entrance that
    /// began at `start`.
    fn tops_through_entrance(
        chat: &Entity<ChatScreen>,
        clock: &Clock,
        start: Duration,
        selectors: &[&'static str],
        cx: &mut gpui::VisualTestContext,
    ) -> Vec<Vec<Pixels>> {
        let mut tops = vec![Vec::new(); selectors.len()];
        let mut at = Duration::ZERO;
        while at <= motion::ENTER.settle + Duration::from_millis(16) {
            clock.at(start + at);
            redraw(chat, cx);
            for (selector, tops) in selectors.iter().zip(&mut tops) {
                tops.push(bounds(cx, selector).origin.y);
            }
            at += Duration::from_millis(16);
        }
        tops
    }

    /// Every frame-to-frame move stays within what the easing allows: no
    /// single-frame jump.
    fn assert_glides(tops: &[Pixels], label: &str) {
        let total = (tops[0] - tops[tops.len() - 1]).abs();
        // ease_out_cubic is steepest at its start: 3x the mean speed, or
        // 16 ms * 3 / 180 ms of the distance per frame.
        let limit = total * 0.3 + px(1.);
        for pair in tops.windows(2) {
            assert!(
                (pair[1] - pair[0]).abs() <= limit,
                "{label} jumped {:?} in one frame (limit {limit:?}): {tops:?}",
                pair[1] - pair[0]
            );
        }
    }

    #[gpui::test]
    fn a_row_arriving_while_scrolled_up_rises_without_a_layout_change(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let (chat, cx) = pane(cx, 3);
        assert!(!in_flight(&chat, clock.0, cx), "history arrives at rest");
        chat.update(cx, |chat, cx| {
            chat.list_state.pause_following_tail();
            chat.apply_incoming_item("s1", item("live", "message", Some("Hello")), cx);
        });
        redraw(&chat, cx);
        let entering = bounds(cx, "timeline-row-live");

        let midway = clock.at(motion::ENTER.settle / 2);
        let progress = chat.update(cx, |chat, _| chat.row_motion.arrival("live", midway, false));
        assert!(
            progress > 0. && progress < 1.,
            "mid-entrance, got {progress}"
        );
        assert!(in_flight(&chat, midway, cx), "frames continue mid-entrance");

        let done = clock.at(motion::ENTER.settle);
        redraw(&chat, cx);
        let settled = bounds(cx, "timeline-row-live");
        assert_eq!(entering.size, settled.size, "the rise never changes layout");
        assert_eq!(entering.origin.y - settled.origin.y, motion::RISE);
        assert!(!in_flight(&chat, done, cx), "frames stop once it settles");

        // Scrolled away and back, the row is drawn at rest: no replay.
        chat.update(cx, |chat, _| {
            chat.list_state.scroll_to(gpui::ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
        });
        redraw(&chat, cx);
        chat.update(cx, |chat, _| chat.list_state.scroll_to_end());
        redraw(&chat, cx);
        assert_eq!(cx.debug_bounds("timeline-row-live"), Some(settled));
        assert!(!in_flight(&chat, done, cx));
    }

    #[gpui::test]
    fn a_tail_row_grows_into_place_and_older_rows_glide(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let (chat, cx) = pane(cx, 30);
        let before = bounds(cx, "timeline-row-h29");
        chat.update(cx, |chat, cx| {
            chat.apply_incoming_item(
                "s1",
                item("live", "message", Some("Hello\n\nA second paragraph")),
                cx,
            );
        });
        let tops = tops_through_entrance(&chat, &clock, Duration::ZERO, &["timeline-row-h29"], cx)
            .remove(0);
        assert!(
            (tops[0] - before.origin.y).abs() <= px(1.),
            "older rows hold still on the arrival frame: {before:?} then {tops:?}"
        );
        assert!(
            tops[tops.len() - 1] < before.origin.y,
            "older rows made room"
        );
        assert!(
            tops.windows(2).all(|pair| pair[1] <= pair[0]),
            "older rows only rise: {tops:?}"
        );
        assert_glides(&tops, "an older row");
        assert!(!in_flight(&chat, clock.at(motion::ENTER.settle), cx));

        // The settled layout is the one without motion.
        let older = bounds(cx, "timeline-row-h29");
        let live = bounds(cx, "timeline-row-live");
        chat.update(cx, |chat, _| {
            let rows = chat.timeline.clone();
            chat.replace_timeline(rows);
        });
        redraw(&chat, cx);
        assert_eq!(bounds(cx, "timeline-row-h29"), older);
        assert_eq!(bounds(cx, "timeline-row-live"), live);
    }

    #[gpui::test]
    fn a_reply_streaming_while_it_opens_ends_at_its_true_height(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let (chat, cx) = pane(cx, 30);
        chat.update(cx, |chat, cx| {
            chat.apply_incoming_item("s1", item("reply", "message", Some("Answer:")), cx);
        });
        redraw(&chat, cx);
        clock.at(motion::ENTER.settle / 3);
        redraw(&chat, cx);
        chat.update(cx, |chat, cx| {
            chat.apply_incoming_item(
                "s1",
                AgentTimelineItem {
                    merge: "append".to_string(),
                    text: Some("\n\nMore lines\n\nAnd more".to_string()),
                    ..item("reply", "message", None)
                },
                cx,
            );
        });
        for step in [
            motion::ENTER.settle / 2,
            motion::ENTER.settle * 3 / 4,
            motion::ENTER.settle,
        ] {
            clock.at(step);
            redraw(&chat, cx);
        }
        let older = bounds(cx, "timeline-row-h29");
        let reply = bounds(cx, "timeline-row-reply");
        chat.update(cx, |chat, _| {
            let rows = chat.timeline.clone();
            chat.replace_timeline(rows);
        });
        redraw(&chat, cx);
        assert_eq!(bounds(cx, "timeline-row-h29"), older);
        assert_eq!(bounds(cx, "timeline-row-reply"), reply);
    }

    #[gpui::test]
    fn the_sent_bubble_rises_in_and_its_status_does_not(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let (chat, cx) = pane(cx, 3);
        chat.update(cx, |chat, _| {
            let preview = sending::SendPreview::new(Some("s1".into()), "hello", &[])
                .capture_timeline(&chat.timeline);
            chat.sending_previews.insert("send-1".into(), preview);
        });
        redraw(&chat, cx);
        let entering = bounds(cx, "pending-send-body");
        let status = bounds(cx, "pending-send-status");
        clock.at(motion::ENTER.settle);
        redraw(&chat, cx);
        let settled = bounds(cx, "pending-send-body");
        assert_eq!(entering.origin.y - settled.origin.y, motion::RISE);
        assert_eq!(entering.size, settled.size);
        assert_eq!(
            bounds(cx, "pending-send-status"),
            status,
            "the status line has no offset of its own or its parent's"
        );
        assert_eq!(status.size.height, WAITING_ROW_HEIGHT);
    }

    #[gpui::test]
    fn sending_opens_the_slot_so_older_rows_glide_up(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let (chat, cx) = pane(cx, 30);
        let before = bounds(cx, "timeline-row-h29");
        chat.update(cx, |chat, _| {
            let preview = sending::SendPreview::new(Some("s1".into()), "hello", &[])
                .capture_timeline(&chat.timeline);
            chat.sending_previews.insert("send-1".into(), preview);
        });
        let tops = tops_through_entrance(&chat, &clock, Duration::ZERO, &["timeline-row-h29"], cx)
            .remove(0);
        assert!(
            (tops[0] - before.origin.y).abs() <= px(1.),
            "older rows hold still on the send frame: {before:?} then {tops:?}"
        );
        assert!(tops[tops.len() - 1] < before.origin.y, "the slot made room");
        assert!(
            tops.windows(2).all(|pair| pair[1] <= pair[0]),
            "older rows only rise: {tops:?}"
        );
        assert_glides(&tops, "an older row");
        let older = bounds(cx, "timeline-row-h29");
        let bubble = bounds(cx, "pending-send-body");
        let status = bounds(cx, "pending-send-status");

        // The settled layout is the one without motion.
        cx.update(|_, cx| cx.set_reduce_motion(true));
        redraw(&chat, cx);
        assert_eq!(bounds(cx, "timeline-row-h29"), older);
        assert_eq!(bounds(cx, "pending-send-body"), bubble);
        assert_eq!(bounds(cx, "pending-send-status"), status);
    }

    #[gpui::test]
    fn the_first_send_in_an_empty_task_opens_its_slot(cx: &mut TestAppContext) {
        // The whole screen, so the empty state draws in place of the
        // transcript until the first send.
        struct ScreenHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for ScreenHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().flex().flex_col().child(self.chat.clone())
            }
        }
        let clock = Clock::start();
        let chat = screen(cx);
        // A new task: a blank transcript replaced the last one.
        chat.update(cx, |chat, _| chat.replace_timeline(Vec::new()));
        let (_host, cx) = cx.add_window_view(|_, _| ScreenHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        cx.run_until_parked();
        assert!(chat.read_with(cx, |chat, _| chat.shows_empty_state()));
        chat.update(cx, |chat, _| {
            let preview = sending::SendPreview::new(Some("s1".into()), "hello", &[])
                .capture_timeline(&chat.timeline);
            chat.sending_previews.insert("send-1".into(), preview);
        });
        redraw(&chat, cx);
        let shown = |chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext| {
            chat.read_with(cx, |chat, _| chat.row_motion.slot_shown.get())
        };
        let sent = shown(&chat, cx);
        clock.at(motion::ENTER.settle * 2);
        redraw(&chat, cx);
        let open = shown(&chat, cx);
        assert!(open > px(0.), "the slot shows its status");
        assert!(
            sent < open,
            "the send opens the slot rather than showing it at full height: {sent:?} then {open:?}"
        );
    }

    /// The newest history row's top before `land`, and through the entrance
    /// of the row it adds, once the slot under the transcript is open.
    fn older_row_through_error(
        chat: &Entity<ChatScreen>,
        clock: &Clock,
        land: impl FnOnce(&mut ChatScreen, &mut Context<ChatScreen>),
        cx: &mut gpui::VisualTestContext,
    ) -> (Pixels, Vec<Pixels>) {
        // The slot appears, then opens over ENTER.
        redraw(chat, cx);
        let start = motion::ENTER.settle * 2;
        clock.at(start);
        redraw(chat, cx);
        assert!(
            chat.read_with(cx, |chat, _| chat.row_motion.slot_shown.get()) > px(0.),
            "the slot is open before the error"
        );
        let before = bounds(cx, "timeline-row-h29").origin.y;
        chat.update(cx, land);
        let tops = tops_through_entrance(chat, clock, start, &["timeline-row-h29"], cx).remove(0);
        (before, tops)
    }

    #[gpui::test]
    fn a_run_error_takes_the_waiting_rows_place(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let (chat, cx) = pane(cx, 30);
        // A run is going and nothing has come back yet: its line waits.
        chat.update(cx, |chat, _| {
            chat.active_runs.insert("s1".into(), "run-1".into());
            chat.awaiting_first_token = true;
        });
        let (before, tops) = older_row_through_error(
            &chat,
            &clock,
            |chat, cx| {
                for event in [
                    maple_agent::agent::AgentRunEvent::Error(item(
                        "failed",
                        "error",
                        Some("The model is unavailable."),
                    )),
                    maple_agent::agent::AgentRunEvent::Finished(
                        maple_agent::agent::AgentRunTerminal::Completed,
                    ),
                ] {
                    chat.handle_service_event(
                        AgentServiceEvent::Run {
                            session_id: "s1".into(),
                            run_id: "run-1".into(),
                            event,
                        },
                        cx,
                    );
                }
            },
            cx,
        );
        assert!(
            (tops[0] - before).abs() <= px(1.),
            "older rows hold still as the error replaces the line: {before:?} then {tops:?}"
        );
        assert_glides(&tops, "an older row");
    }

    #[gpui::test]
    fn a_failed_send_reports_its_error_in_the_slots_place(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let (chat, cx) = pane(cx, 30);
        chat.update(cx, |chat, _| {
            let preview = sending::SendPreview::new(Some("s1".into()), "hello", &[])
                .capture_timeline(&chat.timeline);
            chat.sending_previews.insert("send-1".into(), preview);
            chat.awaiting_first_token = true;
        });
        let (before, tops) = older_row_through_error(
            &chat,
            &clock,
            |chat, cx| {
                let backend = chat.backend.clone();
                chat.finish_send(
                    "send-1".into(),
                    UnresolvedSend {
                        backend,
                        outcome: None,
                        session: "s1".into(),
                        text: "hello".into(),
                        attachments: vec![],
                        from_composer: false,
                        queue_edit_restore: None,
                    },
                    Err(UiFailure::Local(
                        "chat-upload-cancelled-unsent",
                        "Upload cancelled. No message was sent.",
                    )),
                    cx,
                );
            },
            cx,
        );
        assert!(
            chat.read_with(cx, |chat, _| chat
                .timeline
                .iter()
                .any(|row| row.item_type == "error")),
            "the failure shows as an error row"
        );
        assert!(
            (tops[0] - before).abs() <= px(1.),
            "older rows hold still as the error replaces the bubble: {before:?} then {tops:?}"
        );
        assert_glides(&tops, "an older row");
    }

    #[gpui::test]
    fn the_real_row_takes_over_from_the_bubble_without_a_jump(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let (chat, cx) = pane(cx, 30);
        chat.update(cx, |chat, _| {
            let preview = sending::SendPreview::new(Some("s1".into()), "hello", &[])
                .capture_timeline(&chat.timeline);
            chat.sending_previews.insert("send-1".into(), preview);
        });
        redraw(&chat, cx);
        let start = motion::ENTER.settle * 2;
        clock.at(start);
        redraw(&chat, cx);
        let bubble = bounds(cx, "pending-send-body");
        let older = bounds(cx, "timeline-row-h29");
        let status = bounds(cx, "pending-send-status");

        chat.update(cx, |chat, cx| {
            chat.handle_service_event(
                AgentServiceEvent::TimelineItem {
                    session_id: "s1".into(),
                    run_id: Some("run-1".into()),
                    item: user_item("mine", "hello"),
                },
                cx,
            );
        });
        let tops = tops_through_entrance(
            &chat,
            &clock,
            start,
            &[
                "timeline-row-mine",
                "timeline-row-h29",
                "pending-send-status",
            ],
            cx,
        );
        assert!(cx.debug_bounds("pending-send-body").is_none(), "handed off");
        assert!(
            (tops[0][0] - bubble.origin.y).abs() <= px(1.),
            "the row starts where the bubble was: {bubble:?} then {:?}",
            tops[0]
        );
        assert!(
            (tops[1][0] - older.origin.y).abs() <= px(1.),
            "older rows hold still on the handoff frame: {older:?} then {:?}",
            tops[1]
        );
        assert!(
            tops[2].iter().all(|top| *top == status.origin.y),
            "the status line keeps its slot: {:?}",
            tops[2]
        );
        assert_glides(&tops[0], "the handed-off row");
        assert_glides(&tops[1], "an older row");
    }

    /// A row from a real host carries a run-local identity, and the
    /// transcript files it under a key made from that, not under the id the
    /// event names. The bubble must still hand off to it: the row starts
    /// where the bubble was, older rows hold still, and it does not fade in
    /// a second time.
    #[gpui::test]
    fn a_row_keyed_by_its_live_identity_still_takes_over_from_the_bubble(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let (chat, cx) = pane(cx, 30);
        chat.update(cx, |chat, _| {
            let preview = sending::SendPreview::new(Some("s1".into()), "hello", &[])
                .capture_timeline(&chat.timeline);
            chat.sending_previews.insert("send-1".into(), preview);
        });
        redraw(&chat, cx);
        let start = motion::ENTER.settle * 2;
        clock.at(start);
        redraw(&chat, cx);
        let bubble = bounds(cx, "pending-send-body");
        let older = bounds(cx, "timeline-row-h29");

        chat.update(cx, |chat, cx| {
            let mut mine = user_item("event-id", "hello");
            mine.live = Some(maple_agent::agent::AgentLiveRowIdentity {
                run_id: "run-1".into(),
                occurrence: 1,
            });
            chat.handle_service_event(
                AgentServiceEvent::TimelineItem {
                    session_id: "s1".into(),
                    run_id: Some("run-1".into()),
                    item: mine,
                },
                cx,
            );
        });
        let tops = tops_through_entrance(
            &chat,
            &clock,
            start,
            &["timeline-row-live:run-1:1", "timeline-row-h29"],
            cx,
        );
        assert!(cx.debug_bounds("pending-send-body").is_none(), "handed off");
        assert!(
            (tops[0][0] - bubble.origin.y).abs() <= px(1.),
            "the row starts where the bubble was: {bubble:?} then {:?}",
            tops[0]
        );
        assert!(
            (tops[1][0] - older.origin.y).abs() <= px(1.),
            "older rows hold still on the handoff frame: {older:?} then {:?}",
            tops[1]
        );
        assert_glides(&tops[1], "an older row");
    }

    #[gpui::test]
    fn history_task_switches_paging_and_reconnects_do_not_animate(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let chat = screen(cx);
        chat.update(cx, |chat, cx| {
            let now = clock.0;
            // A history load.
            chat.replace_timeline(vec![
                user_item("u1", "hi"),
                item("a1", "message", Some("yo")),
            ]);
            assert_eq!(chat.row_motion.arrival("a1", now, false), 1.);
            // Another task's snapshot replaces a row that was still entering.
            chat.apply_incoming_item("s1", item("a2", "message", Some("more")), cx);
            assert!(chat.row_motion.arrival("a2", now, false) < 1.);
            chat.set_active_session(
                AgentSessionSummary {
                    web_enabled: true,
                    permission_mode: Default::default(),
                    state: maple_agent::agent::AgentTaskState::Active,
                    acp: false,
                    id: "s2".to_string(),
                    title: "Other".to_string(),
                    project_root: "/tmp/proj".to_string(),
                    created_ms: 0,
                    updated_ms: 0,
                    message_count: 1,
                    model: None,
                    thinking_level: None,
                    config_revision: None,
                },
                vec![
                    item("a2", "message", Some("more")),
                    item("b1", "message", None),
                ],
                HashMap::new(),
                cx,
            );
            assert_eq!(chat.row_motion.arrival("a2", now, false), 1.);
            assert_eq!(chat.row_motion.arrival("b1", now, false), 1.);
            // A forward history page is open: live rows wait for a reload.
            chat.pages.after = true;
            chat.apply_incoming_item("s2", item("paged", "message", Some("x")), cx);
            assert_eq!(chat.row_motion.arrival("paged", now, false), 1.);
            chat.pages.after = false;
            // Pushes replayed after a reconnect rebuild the transcript.
            chat.replay_after_reconnect(
                vec![AgentServiceEvent::TimelineItem {
                    session_id: "s2".into(),
                    run_id: None,
                    item: item("replayed", "message", Some("x")),
                }],
                cx,
            );
            assert!(
                chat.timeline.iter().any(|row| row.id == "replayed"),
                "the replayed push landed"
            );
            assert_eq!(chat.row_motion.arrival("replayed", now, false), 1.);
            assert!(!chat.row_motion.settle(now, false));
            // Reduced motion: a live row is at rest at once.
            chat.apply_incoming_item("s2", item("live", "message", Some("x")), cx);
            assert_eq!(chat.row_motion.arrival("live", now, true), 1.);
            assert!(!chat.row_motion.settle(now, true));
        });
    }

    #[gpui::test]
    fn streaming_into_a_row_does_not_restart_its_entrance(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let chat = screen(cx);
        let chunk = || AgentTimelineItem {
            merge: "append".to_string(),
            text: Some(" more".to_string()),
            ..item("reply", "message", None)
        };
        chat.update(cx, |chat, cx| {
            chat.apply_incoming_item("s1", item("reply", "message", Some("Hi")), cx);
            let midway = clock.at(motion::ENTER.settle / 2);
            let before = chat.row_motion.arrival("reply", midway, false);
            chat.apply_incoming_item("s1", chunk(), cx);
            assert_eq!(chat.row_motion.arrival("reply", midway, false), before);
            let done = clock.at(motion::ENTER.settle);
            assert!(!chat.row_motion.settle(done, false));
            chat.apply_incoming_item("s1", chunk(), cx);
            assert_eq!(chat.timeline[0].text.as_deref(), Some("Hi more more"));
            assert_eq!(chat.row_motion.arrival("reply", done, false), 1.);
            assert!(!chat.row_motion.settle(done, false));
        });
    }

    #[gpui::test]
    fn the_row_replacing_the_send_preview_does_not_enter_again(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let chat = screen(cx);
        chat.update(cx, |chat, cx| {
            let preview = sending::SendPreview::new(Some("s1".into()), "hello", &[])
                .capture_timeline(&chat.timeline);
            chat.sending_previews.insert("send-1".into(), preview);
            assert!(chat.has_send_feedback());
            let projected = |id: &str, run: &str| AgentServiceEvent::TimelineItem {
                session_id: "s1".into(),
                run_id: Some(run.into()),
                item: user_item(id, "hello"),
            };
            chat.handle_service_event(projected("mine", "run-1"), cx);
            assert_eq!(chat.timeline.len(), 1);
            assert_eq!(chat.row_motion.arrival("mine", clock.0, false), 1.);
            // A message sent from another computer has no preview here.
            chat.handle_service_event(projected("theirs", "run-2"), cx);
            assert!(chat.row_motion.arrival("theirs", clock.0, false) < 1.);
        });
    }

    #[gpui::test]
    fn opening_a_task_shows_the_spinner_only_after_a_moment(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let chat = screen(cx);
        chat.update(cx, |chat, cx| {
            chat.select_session("s2", cx);
            assert_eq!(chat.loading_session.as_deref(), Some("s2"));
            assert!(!chat.loading_spinner_due());
            clock.at(super::super::LOADING_SPINNER_DELAY - Duration::from_millis(1));
            assert!(!chat.loading_spinner_due());
            clock.at(super::super::LOADING_SPINNER_DELAY);
            assert!(chat.loading_spinner_due());
            // Clicking the same task again keeps the open's start time.
            chat.select_session("s2", cx);
            assert!(chat.loading_spinner_due());
        });
    }

    fn run_event(event: maple_agent::agent::AgentRunEvent) -> AgentServiceEvent {
        AgentServiceEvent::Run {
            session_id: "s1".into(),
            run_id: "run-1".into(),
            event,
        }
    }

    fn tool_call(id: &str) -> AgentTimelineItem {
        AgentTimelineItem {
            title: Some("Terminal: cargo test".to_string()),
            status: Some("completed".to_string()),
            ..item(id, "tool", None)
        }
    }

    #[gpui::test]
    fn a_chunks_steps_stay_folded_until_its_header_is_clicked(cx: &mut TestAppContext) {
        let _clock = Clock::start();
        let (chat, cx) = pane(cx, 30);
        // A finished turn after the history: two steps, then the reply.
        chat.update(cx, |chat, _| {
            let mut rows = chat.timeline.clone();
            rows.extend([
                user_item("ask", "Run the tests"),
                tool_call("call"),
                item("thought", "thinking", Some("The suite is green.")),
                item("reply", "message", Some("All tests pass.")),
            ]);
            chat.replace_timeline(rows);
        });
        redraw(&chat, cx);
        let line = bounds(cx, "turn-line");
        assert!(
            cx.debug_bounds("tool-card").is_none() && cx.debug_bounds("thinking-title").is_none(),
            "the steps start folded"
        );
        let folded_reply = bounds(cx, "timeline-row-reply");

        cx.simulate_click(line.center(), gpui::Modifiers::default());
        redraw(&chat, cx);
        assert!(
            cx.debug_bounds("tool-card").is_none(),
            "the turn line is informational"
        );
        let header = bounds(cx, "activity-chunk-call");
        cx.simulate_click(header.center(), gpui::Modifiers::default());
        redraw(&chat, cx);
        let call = bounds(cx, "tool-card");
        let thought = bounds(cx, "thinking-title");
        assert_eq!(
            bounds(cx, "turn-line").origin,
            line.origin,
            "the line holds its place as its steps open"
        );
        assert!(
            call.top() >= line.bottom() && thought.top() >= call.bottom(),
            "the steps open under the line, in order: {line:?}, {call:?}, {thought:?}"
        );

        let header = bounds(cx, "activity-chunk-call");
        cx.simulate_click(header.center(), gpui::Modifiers::default());
        redraw(&chat, cx);
        assert!(
            cx.debug_bounds("tool-card").is_none(),
            "the steps fold again"
        );
        assert_eq!(
            bounds(cx, "timeline-row-reply").origin.y - bounds(cx, "turn-line").origin.y,
            folded_reply.origin.y - line.origin.y,
            "folded, the reply sits under the line as before"
        );
    }

    #[gpui::test]
    fn show_tool_call_details_opens_every_turn(cx: &mut TestAppContext) {
        let _clock = Clock::start();
        let (chat, cx) = pane(cx, 0);
        chat.update(cx, |chat, _| {
            chat.tool_details = true;
            chat.replace_timeline(vec![user_item("ask", "Run the tests"), tool_call("call")]);
        });
        redraw(&chat, cx);
        assert!(
            bounds(cx, "tool-card").top() >= bounds(cx, "turn-line").bottom(),
            "the setting shows the steps under the line without a click"
        );
    }

    #[gpui::test]
    fn the_line_hands_off_without_a_jump_as_the_first_chunk_enters(cx: &mut TestAppContext) {
        let clock = Clock::start();
        let (chat, cx) = pane(cx, 30);
        // A run is going and nothing has come back yet: the line waits
        // under the transcript.
        chat.update(cx, |chat, _| {
            chat.active_runs.insert("s1".into(), "run-1".into());
            chat.awaiting_first_token = true;
        });
        redraw(&chat, cx);
        let start = motion::ENTER.settle * 2;
        clock.at(start);
        redraw(&chat, cx);
        let waiting = bounds(cx, "turn-line");
        let older = bounds(cx, "timeline-row-h29");
        chat.update(cx, |chat, cx| {
            chat.handle_service_event(
                run_event(maple_agent::agent::AgentRunEvent::TimelineItem(tool_call(
                    "call",
                ))),
                cx,
            );
        });
        let tops =
            tops_through_entrance(&chat, &clock, start, &["turn-line", "timeline-row-h29"], cx);
        assert_eq!(tops[0][0], waiting.origin.y, "the line hands off in place");
        assert_eq!(
            tops[1][0], older.origin.y,
            "older rows do not jump on handoff"
        );
        assert_glides(&tops[0], "the line above the arriving chunk header");
        assert_glides(&tops[1], "the history above the arriving chunk header");
        for (line, history) in tops[0].iter().zip(&tops[1]) {
            assert_eq!(
                *line - *history,
                waiting.origin.y - older.origin.y,
                "the header's entrance moves the line and history together"
            );
        }
        assert!(
            bounds(cx, "activity-chunk-call").top() >= bounds(cx, "turn-line").bottom(),
            "the inline disclosure settles below the informational line"
        );
    }

    #[gpui::test]
    fn a_turn_keeps_how_long_it_worked_less_the_wait_for_an_answer(cx: &mut TestAppContext) {
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal};

        let clock = Clock::start();
        let chat = screen(cx);
        chat.update(cx, |chat, cx| {
            chat.replace_timeline(vec![user_item("ask", "Push the branch")]);
            chat.handle_service_event(run_event(AgentRunEvent::Started), cx);
            chat.handle_service_event(
                run_event(AgentRunEvent::TimelineItem(tool_call("call"))),
                cx,
            );
            // Four seconds in, Maple asks; the answer takes 26 more.
            clock.at(Duration::from_secs(4));
            chat.handle_service_event(
                AgentServiceEvent::Question {
                    session_id: "s1".into(),
                    request_id: "req-1".into(),
                    questions: vec![maple_agent::agent::AgentQuestion {
                        multi_select: false,
                        id: "q1".into(),
                        header: "Question".into(),
                        question: "Push to main?".into(),
                        options: Vec::new(),
                        permission: None,
                    }],
                },
                cx,
            );
            clock.at(Duration::from_secs(30));
            chat.handle_service_event(
                AgentServiceEvent::QuestionResolved {
                    request_id: "req-1".into(),
                },
                cx,
            );
            clock.at(Duration::from_secs(37));
            chat.handle_service_event(
                run_event(AgentRunEvent::Finished(AgentRunTerminal::Completed)),
                cx,
            );
            assert_eq!(
                chat.turn_worked.get("call"),
                Some(&Duration::from_secs(11)),
                "the turn worked 4 s before the question and 7 s after the answer"
            );
        });
    }

    #[gpui::test]
    fn a_finished_turn_lists_what_it_changed_under_its_reply(cx: &mut TestAppContext) {
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal};

        let _clock = Clock::start();
        let (chat, cx) = pane(cx, 0);
        chat.update(cx, |chat, cx| {
            chat.replace_timeline(vec![user_item("ask", "Cap the wait")]);
            chat.handle_service_event(run_event(AgentRunEvent::Started), cx);
            for row in [
                AgentTimelineItem {
                    status: Some("completed".to_string()),
                    label: Some(maple_agent::agent::AgentTimelineLabel {
                        kind: "tool".into(),
                        name: Some("edit".into()),
                        detail: None,
                    }),
                    input: Some(serde_json::json!({
                        "path": "src/net/retry.rs",
                        "edits": [{
                            "oldText": "loop {",
                            "newText": "let deadline = now + MAX;\nloop {",
                        }],
                    })),
                    ..item("edit", "tool", None)
                },
                item("reply", "message", Some("Done.")),
            ] {
                chat.handle_service_event(run_event(AgentRunEvent::TimelineItem(row)), cx);
            }
        });
        redraw(&chat, cx);
        assert!(
            cx.debug_bounds("turn-changes").is_none(),
            "a turn still running has not finished changing things"
        );

        chat.update(cx, |chat, cx| {
            chat.handle_service_event(
                run_event(AgentRunEvent::Finished(AgentRunTerminal::Completed)),
                cx,
            );
        });
        // Past the reply's entrance, so its row has its full height.
        motion::set_test_now(Some(motion::now() + motion::ENTER.settle * 2));
        redraw(&chat, cx);
        let card = bounds(cx, "turn-changes");
        let reply = bounds(cx, "timeline-row-reply");
        assert!(
            card.top() > reply.top() && card.bottom() <= reply.bottom(),
            "the card sits in the reply's row, which grew to hold it: {card:?} in {reply:?}"
        );
        assert!(
            cx.debug_bounds("turn-change-diff").is_none(),
            "a file's changes start folded"
        );

        let file = bounds(cx, "turn-change").center();
        cx.simulate_click(file, gpui::Modifiers::default());
        redraw(&chat, cx);
        let diff = bounds(cx, "turn-change-diff");
        let opened = bounds(cx, "turn-changes");
        let reply = bounds(cx, "timeline-row-reply");
        assert!(
            opened.size.height > card.size.height
                && diff.top() > opened.top()
                && diff.bottom() <= opened.bottom()
                && opened.bottom() <= reply.bottom(),
            "the file's changes open inside the card, and the row grows again: \
             {diff:?} in {opened:?} in {reply:?}"
        );
    }

    #[gpui::test]
    fn partial_or_clipped_turn_inputs_do_not_claim_a_complete_change_card(cx: &mut TestAppContext) {
        let (chat, cx) = pane(cx, 0);
        chat.update(cx, |chat, _cx| {
            let edit = file_tool(
                "edit",
                serde_json::json!({
                    "path": "src/timed.rs",
                    "edits": [{"oldText": "loop {", "newText": "bounded_loop {"}]
                }),
            );
            let reply = item("reply", "message", Some("Done."));
            chat.replace_timeline(vec![edit.clone(), reply.clone()]);
            assert!(chat.changes_under(1).is_none(), "no known turn start");

            chat.replace_timeline(vec![
                user_item("ask", "Bound the loop"),
                edit.clone(),
                reply.clone(),
            ]);
            let (_, card) = chat.changes_under(2).expect("complete turn data");
            assert_eq!(card.files(), vec![("src/timed.rs", "+1", "−1")]);

            let mut clipped = edit;
            clipped.truncated = Some(1);
            chat.replace_timeline(vec![
                user_item("ask", "Bound the loop"),
                clipped,
                item("reply", "message", Some("Done.")),
            ]);
            assert!(chat.changes_under(2).is_none(), "input may be incomplete");

            // A window that retains its beginning can still have evicted
            // the last edit and final reply, leaving an interim reply at
            // the tail. A finished run cannot make the cuts disappear.
            chat.replace_timeline(vec![
                user_item("ask", "Bound the loop"),
                file_tool(
                    "edit",
                    serde_json::json!({
                        "path": "src/timed.rs",
                        "edits": [{"oldText": "a", "newText": "A"}]
                    }),
                ),
                item("interim", "message", Some("Checking.")),
            ]);
            chat.pages.after = true;
            assert!(chat.changes_under(2).is_none());
            chat.pages.after = false;
            assert!(chat.changes_under(2).is_some());
        });
    }

    #[gpui::test]
    fn a_live_snapshot_with_newest_rows_does_not_fake_a_finished_turn(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentRunEvent;

        let (chat, cx) = pane(cx, 0);
        chat.update(cx, |chat, cx| {
            chat.handle_service_event(run_event(AgentRunEvent::Started), cx);
            for row in [
                user_item("ask", "Run the test"),
                file_tool(
                    "edit",
                    serde_json::json!({
                        "path": "src/lib.rs",
                        "edits": [{"oldText": "fn old() {}", "newText": "fn fixed() {}"}]
                    }),
                ),
                item("reply", "message", Some("I will verify this.")),
            ] {
                chat.handle_service_event(run_event(AgentRunEvent::TimelineItem(row)), cx);
            }
            // The host's page left out some of the run's live rows.
            chat.pages.snapshot_partial = true;
            assert!(chat.changes_under(2).is_none());
            assert!(matches!(chat.turn_line(1, false), turn::Line::Live { .. }));

            chat.handle_service_event(
                run_event(AgentRunEvent::Finished(
                    maple_agent::agent::AgentRunTerminal::Completed,
                )),
                cx,
            );
            assert!(chat.changes_under(2).is_none());
            chat.pages.snapshot_partial = false;
            chat.pages.after = true;
            assert!(chat.changes_under(2).is_none());
            chat.pages.after = false;
            assert!(chat.changes_under(2).is_some());
        });
    }

    #[gpui::test]
    fn paged_and_externally_started_history_does_not_become_live(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentRunEvent;

        let (chat, cx) = pane(cx, 0);
        chat.update(cx, |chat, cx| {
            chat.replace_timeline(vec![
                user_item("old-user", "old request"),
                file_tool(
                    "edit",
                    serde_json::json!({
                        "path": "old",
                        "edits": [{"oldText": "a", "newText": "A"}]
                    }),
                ),
                item("old-reply", "message", Some("Finished.")),
            ]);
            chat.pages.snapshot_partial = true;
            chat.handle_service_event(run_event(AgentRunEvent::Started), cx);
            assert!(chat.awaiting_first_token);
            assert_eq!(chat.turn_line(1, false), turn::Line::Done { worked: None });

            // While paged back an incoming live row is omitted and marks
            // the gap. That does not make this historical lead the new run.
            chat.pages.after = true;
            chat.pages.snapshot_partial = false;
            chat.handle_service_event(
                run_event(AgentRunEvent::TimelineItem(item("unseen", "tool", None))),
                cx,
            );
            assert!(!chat.awaiting_first_token);
            assert!(chat.pages.has_missed_live());
            assert_eq!(chat.turn_line(1, false), turn::Line::Done { worked: None });
        });
    }

    #[gpui::test]
    fn a_run_whose_rows_a_paged_back_view_missed_keeps_no_time(cx: &mut TestAppContext) {
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal};

        let clock = Clock::start();
        let chat = screen(cx);
        chat.update(cx, |chat, cx| {
            chat.replace_timeline(vec![user_item("ask", "Run the tests")]);
            let row = |row| run_event(AgentRunEvent::TimelineItem(row));
            chat.handle_service_event(run_event(AgentRunEvent::Started), cx);
            chat.handle_service_event(row(tool_call("first")), cx);
            // Paged back in history, the view does not take in the queued
            // message that starts the run's next turn.
            chat.pages.after = true;
            clock.at(Duration::from_secs(5));
            chat.handle_service_event(row(user_item("next", "Now lint")), cx);
            clock.at(Duration::from_secs(9));
            chat.handle_service_event(
                run_event(AgentRunEvent::Finished(AgentRunTerminal::Completed)),
                cx,
            );
            assert_eq!(
                chat.turn_worked.get("first"),
                None,
                "the first turn is not charged for a turn the view never saw begin"
            );
        });
    }

    #[gpui::test]
    fn a_message_queued_into_a_run_ends_the_turn_before_it(cx: &mut TestAppContext) {
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal};

        let clock = Clock::start();
        let chat = screen(cx);
        chat.update(cx, |chat, cx| {
            chat.replace_timeline(vec![user_item("ask", "Run the tests")]);
            let row = |row| run_event(AgentRunEvent::TimelineItem(row));
            chat.handle_service_event(run_event(AgentRunEvent::Started), cx);
            chat.handle_service_event(row(tool_call("first")), cx);
            // Five seconds in, the run takes up a queued message: the
            // same run, the next turn.
            clock.at(Duration::from_secs(5));
            chat.handle_service_event(row(user_item("next", "Now lint")), cx);
            chat.handle_service_event(row(tool_call("second")), cx);
            clock.at(Duration::from_secs(9));
            chat.handle_service_event(
                run_event(AgentRunEvent::Finished(AgentRunTerminal::Completed)),
                cx,
            );
            assert_eq!(
                chat.turn_worked.get("first"),
                Some(&Duration::from_secs(5)),
                "the first turn keeps its own time"
            );
            assert_eq!(
                chat.turn_worked.get("second"),
                Some(&Duration::from_secs(4)),
                "and the second starts from the message that began it"
            );
        });
    }
}
