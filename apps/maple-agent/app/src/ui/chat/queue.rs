//! The pending-message queue: the chips under the composer and the
//! actions that steer, edit, or drop a message the runtime is holding
//! behind the active run.

use crate::ui::motion::HoverBg as _;
use gpui::{
    Context, Div, InteractiveElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, div, point, prelude::FluentBuilder, px,
};
use maple_agent::agent::AgentQueuedMessage;

use super::{COMPOSER_PLACEHOLDER, ChatScreen, QUEUE_EDIT_PLACEHOLDER, QueueEdit};
use crate::backend::QueuedMessageRequest;
use crate::ui::i18n::{UiText, tr};
use crate::ui::icons::icon;
use crate::ui::motion;
use crate::ui::task::Failure as UiFailure;
use crate::ui::theme;

/// A message waiting behind the active run, as its chip shows it.
pub(super) struct QueueChip {
    pub item: AgentQueuedMessage,
    /// The first line of the message.
    pub preview: SharedString,
    /// The chip's element id. One that took over the chip shown while its
    /// message was sent keeps that chip's.
    pub id: SharedString,
}

impl ChatScreen {
    /// Replace the queue. A chip already showing keeps its element, and
    /// with it its finished entrance; a new one can take the element of
    /// the chip shown while its message was sent (`adopt_queued_sends`).
    pub(super) fn set_queue(&mut self, items: Vec<AgentQueuedMessage>) {
        let mut ids: Vec<Option<SharedString>> = items
            .iter()
            .map(|item| {
                self.queue
                    .iter()
                    .find(|chip| chip.item.queue_id == item.queue_id)
                    .map(|chip| chip.id.clone())
            })
            .collect();
        self.adopt_queued_sends(&items, &mut ids);
        self.queue = items
            .into_iter()
            .zip(ids)
            .map(|(item, id)| QueueChip {
                preview: item.text.lines().next().unwrap_or("").to_string().into(),
                id: id.unwrap_or_else(|| format!("queue-chip-{}", item.queue_id).into()),
                item,
            })
            .collect();
    }

    /// Send a queued chip into the active run now.
    fn steer_queued(&mut self, queue_id: &str, cx: &mut Context<Self>) {
        let Some(session_id) = self.selected_session.clone() else {
            return;
        };
        if self.queue_busy || !self.queue.iter().any(|chip| chip.item.queue_id == queue_id) {
            return;
        }
        // Open-task replies may contain only a queue preview. Fetch the full
        // message before creating the send's optimistic state or fingerprint.
        self.queue_busy = true;
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let generation = self.selection_generation;
        let queue_id = queue_id.to_string();
        let target = session_id.clone();
        let queued = queue_id.clone();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<maple_agent::agent::AgentQueuedMessage>(
                        "queued_message",
                        (
                            &user_id,
                            QueuedMessageRequest {
                                task: session_id,
                                queue_id,
                            },
                        ),
                    )
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| {
                this.queue_busy = false;
                if this.selection_generation != generation || !this.is_selected(&target) {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(item) if item.session_id == target && item.queue_id == queued => {
                        this.send_to_session(&target, item.text, true, Some(queued), cx);
                    }
                    Ok(_) => this.notice = Some(UiText::key("chat-queue-changed")),
                    Err(message) => this.notice = Some(message.into()),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Drop a queued chip.
    fn remove_queued(&mut self, queue_id: &str, cx: &mut Context<Self>) {
        let Some(session_id) = self.selected_session.clone() else {
            return;
        };
        if self.queue_busy {
            return;
        }
        self.queue_busy = true;
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let generation = self.selection_generation;
        let queue_id = queue_id.to_string();
        let target = session_id.clone();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<maple_agent::agent::AgentDesktopQueueSnapshot>(
                        "cancel_queued_message",
                        (&user_id, &session_id, &queue_id),
                    )
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| {
                this.queue_busy = false;
                match result {
                    Ok(snapshot) => {
                        if this.is_selected(&target) {
                            this.set_queue(snapshot.items);
                        }
                    }
                    Err(message)
                        if this.selection_generation == generation && this.is_selected(&target) =>
                    {
                        this.notice = Some(message.into());
                    }
                    Err(_) => {}
                }
                cx.notify();
            },
        );
    }

    /// Pull a queued chip into the composer. The runtime holds its place
    /// until the edit is sent (Enter updates it in place) or discarded.
    fn edit_queued(&mut self, queue_id: &str, cx: &mut Context<Self>) {
        let Some(session_id) = self.selected_session.clone() else {
            return;
        };
        if self.queue_busy || self.queue_edit.is_some() {
            return;
        }
        if !self.queue.iter().any(|chip| chip.item.queue_id == queue_id) {
            return;
        }
        self.queue_busy = true;
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let generation = self.selection_generation;
        let queue_id = queue_id.to_string();
        let target = session_id.clone();
        let held_id = queue_id.clone();
        self.call_semantic(
            async move {
                let item = backend
                    .call_presented::<maple_agent::agent::AgentQueuedMessage>(
                        "queued_message",
                        (
                            &user_id,
                            QueuedMessageRequest {
                                task: session_id.clone(),
                                queue_id: queue_id.clone(),
                            },
                        ),
                    )
                    .await
                    .map_err(UiFailure::from)?;
                if item.session_id != session_id || item.queue_id != queue_id {
                    return Ok(None);
                }
                backend
                    .call_presented::<()>(
                        "begin_queued_message_edit",
                        (&user_id, &session_id, &queue_id),
                    )
                    .await
                    .map_err(UiFailure::from)?;
                // Read again under the hold: another client could have edited
                // this message between the first read and acquiring the hold.
                match backend
                    .call_presented::<maple_agent::agent::AgentQueuedMessage>(
                        "queued_message",
                        (
                            &user_id,
                            QueuedMessageRequest {
                                task: session_id.clone(),
                                queue_id: queue_id.clone(),
                            },
                        ),
                    )
                    .await
                    .map_err(UiFailure::from)
                {
                    Ok(current)
                        if current.session_id == session_id && current.queue_id == queue_id =>
                    {
                        Ok(Some(current.text))
                    }
                    result => {
                        let _ = backend
                            .call_presented::<()>(
                                "end_queued_message_edit",
                                (&user_id, &session_id, &queue_id),
                            )
                            .await
                            .map_err(UiFailure::from);
                        result.map(|_| None)
                    }
                }
            },
            cx,
            move |this, result, cx| {
                this.queue_busy = false;
                match result {
                    Ok(Some(text))
                        if this.selection_generation == generation && this.is_selected(&target) =>
                    {
                        let draft = this
                            .composer
                            .as_ref()
                            .map(|composer| composer.read(cx).text())
                            .unwrap_or_default();
                        this.queue_edit = Some(QueueEdit {
                            queue_id: held_id.clone(),
                            draft,
                        });
                        if let Some(composer) = this.composer.clone() {
                            composer.update(cx, |input, cx| {
                                input.set_text(&text, cx);
                                input.set_placeholder_key(QUEUE_EDIT_PLACEHOLDER, cx);
                            });
                        }
                    }
                    Ok(None) => {
                        if this.selection_generation == generation && this.is_selected(&target) {
                            this.notice = Some(UiText::key("chat-queue-changed"));
                        }
                    }
                    Ok(Some(_)) => {
                        // Selection moved while the hold was requested.
                        this.release_queue_hold(&target, &held_id, cx);
                    }
                    Err(message)
                        if this.selection_generation == generation && this.is_selected(&target) =>
                    {
                        this.notice = Some(message.into());
                    }
                    Err(_) => {}
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Drop the edit without changing the queued message; the stashed
    /// draft returns to the composer.
    pub(super) fn discard_queue_edit(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.selected_session.clone() else {
            return;
        };
        if let Some(edit) = self.queue_edit.as_ref() {
            let queue_id = edit.queue_id.clone();
            self.release_queue_hold(&session_id, &queue_id, cx);
        }
        self.finish_queue_edit(cx);
    }

    /// The edit ended (sent or discarded): restore the composer.
    pub(super) fn finish_queue_edit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.queue_edit.take() else {
            return;
        };
        if let Some(composer) = self.composer.clone() {
            composer.update(cx, |input, cx| {
                input.set_text(&edit.draft, cx);
                input.set_placeholder_key(COMPOSER_PLACEHOLDER, cx);
            });
        }
        cx.notify();
    }

    /// An edit cannot follow a session switch; release the hold and put the
    /// composer back.
    pub(super) fn abandon_queue_edit(&mut self, cx: &mut Context<Self>) {
        if self.queue_edit.is_none() {
            return;
        }
        if let (Some(previous), Some(edit)) =
            (self.selected_session.clone(), self.queue_edit.as_ref())
        {
            let queue_id = edit.queue_id.clone();
            self.release_queue_hold(&previous, &queue_id, cx);
        }
        self.finish_queue_edit(cx);
    }

    fn release_queue_hold(&self, session_id: &str, queue_id: &str, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let session_id = session_id.to_string();
        let queue_id = queue_id.to_string();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<()>(
                        "end_queued_message_edit",
                        (&user_id, &session_id, &queue_id),
                    )
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            |_this, result, _cx| {
                if let Err(message) = result {
                    log::debug!("end_queued_message_edit failed: {message:?}");
                }
            },
        );
    }

    /// Chips for messages waiting behind the active run, then for
    /// messages being sent to wait there.
    pub(super) fn render_queue(&self, cx: &mut Context<Self>) -> Option<Div> {
        let sending = self.queued_sends();
        if self.queue.is_empty() && sending.is_empty() {
            return None;
        }
        let action = |id: String, icon_name: &'static str, label: &'static str, busy: bool| {
            div()
                .id(SharedString::from(id))
                .role(gpui::Role::Button)
                .aria_label(tr(label))
                .tooltip(crate::ui::widgets::tooltip(tr(label), None))
                .size_5()
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::RADIUS_SM)
                .when(busy, |button| button.opacity(0.5))
                .hover_bg(gpui::rgb(theme::bg_sidebar_row_hover()))
                .when(busy, |button| button.highlighted(false))
                .when(!busy, |button| button.hover(|style| style.cursor_pointer()))
                .child(icon(icon_name, px(12.), theme::text_secondary()))
        };
        let chip = |id: &SharedString, preview: SharedString, attachments: bool| {
            let selector = id.clone();
            div()
                .debug_selector(move || selector.to_string())
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .rounded(theme::RADIUS_MD)
                .bg(gpui::rgb(theme::bg_elevated()))
                .border_1()
                .border_color(gpui::rgb(theme::border_subtle()))
                .text_sm()
                .text_color(gpui::rgb(theme::text_secondary()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .line_clamp(1)
                        .text_ellipsis()
                        .child(gpui::text!(preview)),
                )
                .when(attachments, |row| {
                    row.child(icon("paperclip", px(12.), theme::text_muted()))
                })
        };
        // A chip rises in when its message is sent and leaves at once. The
        // host's chip takes over the element of the chip shown while the
        // message was sent, so it does not rise in a second time.
        let rise = |chip: Div, id: SharedString| {
            motion::slide_in(chip, id, motion::ENTER, point(px(0.), motion::RISE))
        };
        let busy = self.queue_busy;
        let count = self.queue.len() + sending.len();
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .px_4()
                .pt_3()
                .child(
                    div()
                        .text_xs()
                        .text_color(gpui::rgb(theme::text_muted()))
                        .child(
                            self.messages
                                .get("chat-queue-count", [("count", count.into())]),
                        ),
                )
                .children(self.queue.iter().map(|queued| {
                    let item = &queued.item;
                    let steer_id = item.queue_id.clone();
                    let edit_id = item.queue_id.clone();
                    let remove_id = item.queue_id.clone();
                    let editing = self
                        .queue_edit
                        .as_ref()
                        .is_some_and(|edit| edit.queue_id == item.queue_id);
                    let preview: SharedString = if editing {
                        tr("chat-queue-editing")
                    } else {
                        queued.preview.clone()
                    };
                    let chip = chip(&queued.id, preview, !item.attachments.is_empty())
                        .when(editing, |row| {
                            row.border_color(gpui::rgb(theme::accent()))
                                .text_color(gpui::rgb(theme::text_muted()))
                        })
                        .when(!editing, |row| {
                            row.child(
                                action(
                                    format!("queue-steer-{}", item.queue_id),
                                    "arrow-up",
                                    "chat-queue-send-now",
                                    busy,
                                )
                                .on_click(cx.listener(
                                    move |this, _event, _window, cx| {
                                        this.steer_queued(&steer_id, cx);
                                    },
                                )),
                            )
                            .child(
                                action(
                                    format!("queue-edit-{}", item.queue_id),
                                    "pencil",
                                    "chat-queue-edit",
                                    busy,
                                )
                                .on_click(cx.listener(
                                    move |this, _event, _window, cx| {
                                        this.edit_queued(&edit_id, cx);
                                    },
                                )),
                            )
                            .child(
                                action(
                                    format!("queue-remove-{}", item.queue_id),
                                    "x",
                                    "chat-queue-remove",
                                    busy,
                                )
                                .on_click(cx.listener(
                                    move |this, _event, _window, cx| {
                                        this.remove_queued(&remove_id, cx);
                                    },
                                )),
                            )
                        })
                        .when(editing, |row| {
                            row.child(
                                action(
                                    format!("queue-discard-{}", item.queue_id),
                                    "x",
                                    "chat-queue-discard",
                                    busy,
                                )
                                .on_click(cx.listener(
                                    |this, _event, _window, cx| {
                                        this.discard_queue_edit(cx);
                                    },
                                )),
                            )
                        });
                    rise(chip, queued.id.clone())
                }))
                // Until the host's chip arrives there is nothing to act on:
                // the actions show as busy and take no clicks. Their ids
                // are scoped under the chip's own element.
                .children(sending.into_iter().map(|send| {
                    let chip = chip(&send.id, send.preview.clone(), send.attachments)
                        .child(action(
                            "queue-steer".into(),
                            "arrow-up",
                            "chat-queue-send-now",
                            true,
                        ))
                        .child(action(
                            "queue-edit".into(),
                            "pencil",
                            "chat-queue-edit",
                            true,
                        ))
                        .child(action(
                            "queue-remove".into(),
                            "x",
                            "chat-queue-remove",
                            true,
                        ));
                    rise(chip, send.id.clone())
                })),
        )
    }
}
