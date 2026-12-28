//! Dialogs and operations the screen owns even though the sidebar asks
//! for them: the trust prompt, the remove-project and delete-task
//! confirmations, archiving, deleting, and leaving a task. They touch
//! the canonical session list and the project context, which live here.

use gpui::{Context, Div, div, prelude::*, px};
use maple_agent::agent::{AgentProjectTrustStatus, AgentTaskState};

use crate::ui::i18n::{UiText, tr};

use super::ChatScreen;
use super::computers::{BulkTaskDeleteRequest, TaskAction, TaskActionRequest};
use crate::settings::SidebarItemKey;
use crate::ui::theme;
use crate::ui::widgets;

/// A destructive step that waits for the user's yes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ConfirmDialog {
    /// Remove a project root from the sidebar; its tasks archive.
    RemoveRoot(String),
    /// Delete a task and its stored transcript for good.
    DeleteTask(String),
    /// Confirm on the visible screen before deleting another computer's task.
    DeleteComputerTask {
        target: SidebarItemKey,
        title: String,
    },
    /// One confirmation for the complete viewer-scoped task selection.
    DeleteTasks { targets: Vec<SidebarItemKey> },
    /// Cut the conversation back to just before a sent prompt.
    Rewind {
        /// The task to rewind.
        task: String,
        /// Identity of the prompt row to rewind to.
        rows_epoch: i64,
        row_seq: i64,
        /// The prompt's files won't come back with it.
        has_attachments: bool,
        /// The message box holds unsent text that will be replaced.
        has_draft: bool,
    },
}

/// The words a confirmation shows.
pub(super) struct ConfirmCopy {
    title: gpui::SharedString,
    body: gpui::SharedString,
    /// Extra prose lines under the body, rendered as body text. Empty for
    /// the dialogs that only carry a body.
    pub(super) lines: Vec<gpui::SharedString>,
    /// The path or title shown in monospace under the body, when there is
    /// one.
    detail: Option<String>,
    confirm_label: gpui::SharedString,
}

impl ChatScreen {
    /// Ask for a trust decision when the current project provides skills
    /// or guidance and none is saved yet. Home, the process launch
    /// directory, and the default Maple workspace are already trusted in
    /// that case, so this stays closed.
    pub(super) fn check_project_trust(&mut self, cx: &mut Context<Self>) {
        self.trust_prompt = None;
        let Some(root) = self.project_root.clone() else {
            return;
        };
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call(
            async move { backend.project_trust(&user_id, root).await },
            cx,
            |this, result, cx| {
                if let Ok(status) = result
                    && this.trust_prompts
                    && this.project_root.as_deref() == Some(status.path.as_str())
                    && status.available
                    && !status.protected_features.is_empty()
                    && status.decision.is_none()
                {
                    this.trust_prompt = Some(status);
                    this.dialog_focus.get_or_insert_with(|| cx.focus_handle());
                    this.dialog_focus_pending = true;
                    cx.notify();
                }
            },
        );
    }

    pub(super) fn set_project_trust(
        &mut self,
        path: String,
        trusted: bool,
        cx: &mut Context<Self>,
    ) {
        if self.trust_saving {
            return;
        }
        self.trust_saving = true;
        cx.notify();
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call(
            async move { backend.set_project_trust(&user_id, path, trusted).await },
            cx,
            move |this, result, cx| {
                this.trust_saving = false;
                match result {
                    Ok(status) => {
                        if this.trust_prompt.as_ref().map(|p| &p.path) == Some(&status.path) {
                            this.trust_prompt = None;
                        }
                        this.notice = Some(if trusted {
                            UiText::key("chat-trust-saved")
                        } else {
                            UiText::key("chat-trust-denied")
                        });
                    }
                    Err(message) => this.notice = Some(message.into()),
                }
                cx.notify();
            },
        );
    }

    /// Modal that asks whether project-provided guidance may be used.
    pub(super) fn render_trust_prompt(
        &self,
        status: &AgentProjectTrustStatus,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let name = self.sidebar.read(cx).root_name(&status.path);
        let saving = self.trust_saving;
        let button = |id: &'static str, label: gpui::SharedString, primary: bool| {
            if primary {
                widgets::primary_button(id)
            } else {
                widgets::secondary_button(id)
            }
            .py_1p5()
            .when(saving, |button| button.opacity(0.6))
            .child(gpui::text!(label))
        };
        let keep_path = status.path.clone();
        let trust_path = status.path.clone();
        let key_keep = status.path.clone();
        let key_trust = status.path.clone();
        div()
            .id("trust-backdrop")
            .absolute()
            .size_full()
            .top_0()
            .left_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .child(widgets::dialog_scrim())
            .child(widgets::dialog_card(
                div()
                    .id("trust-card")
                    .role(gpui::Role::Dialog)
                    .aria_label(
                        self.messages
                            .get("chat-trust-title", [("name", name.clone().into())]),
                    )
                    .when_some(self.dialog_focus.clone(), |card, focus| {
                        card.track_focus(&focus)
                    })
                    .key_context("Dialog")
                    .on_key_down(cx.listener(
                        move |this, event: &gpui::KeyDownEvent, _window, cx| {
                            if this.trust_saving {
                                return;
                            }
                            match dialog_key(event) {
                                Some(DialogKey::Confirm) => {
                                    this.set_project_trust(key_trust.clone(), true, cx);
                                    cx.stop_propagation();
                                }
                                Some(DialogKey::Cancel) => {
                                    this.set_project_trust(key_keep.clone(), false, cx);
                                    cx.stop_propagation();
                                }
                                None => {}
                            }
                        },
                    ))
                    .w(px(460.))
                    .p_5()
                    .rounded(theme::RADIUS_XL)
                    .shadow_lg()
                    .bg(gpui::rgb(theme::bg_elevated()))
                    .border_1()
                    .border_color(gpui::rgb(theme::border()))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(gpui::rgb(theme::text_primary()))
                            .child(
                                self.messages
                                    .get("chat-trust-title", [("name", name.clone().into())]),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(gpui::rgb(theme::text_secondary()))
                            .child(tr("chat-trust-description")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(crate::assets::FONT_MONO)
                            .text_color(gpui::rgb(theme::text_muted()))
                            .child(status.path.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(button("trust-keep", tr("chat-trust-keep"), false).on_click(
                                cx.listener(move |this, _event, _window, cx| {
                                    this.set_project_trust(keep_path.clone(), false, cx);
                                }),
                            ))
                            .child(
                                button("trust-allow", tr("chat-trust-allow"), true).on_click(
                                    cx.listener(move |this, _event, _window, cx| {
                                        this.set_project_trust(trust_path.clone(), true, cx);
                                    }),
                                ),
                            ),
                    ),
            ))
    }

    /// Ask before a project leaves the sidebar.
    pub(super) fn request_remove_root(&mut self, root: &str, cx: &mut Context<Self>) {
        self.open_confirm(ConfirmDialog::RemoveRoot(root.to_string()), cx);
    }

    /// Ask before a task is deleted for good.
    pub(super) fn request_delete_task(&mut self, session_id: &str, cx: &mut Context<Self>) {
        self.open_confirm(ConfirmDialog::DeleteTask(session_id.to_string()), cx);
    }

    pub(super) fn request_delete_computer_task(
        &mut self,
        target: SidebarItemKey,
        title: String,
        cx: &mut Context<Self>,
    ) {
        self.open_confirm(ConfirmDialog::DeleteComputerTask { target, title }, cx);
    }

    pub(super) fn open_confirm(&mut self, dialog: ConfirmDialog, cx: &mut Context<Self>) {
        self.confirm = Some(dialog);
        self.dialog_focus.get_or_insert_with(|| cx.focus_handle());
        self.dialog_focus_pending = true;
        cx.notify();
    }

    /// Dismiss the modal and put the next render's keyboard focus back on
    /// the screen instead of leaving it on a removed focus node.
    pub(super) fn dismiss_confirm(&mut self, cx: &mut Context<Self>) {
        self.confirm = None;
        self.screen_focus_pending = true;
        cx.notify();
    }

    /// The user said yes to the open confirmation.
    pub(super) fn accept_confirm(&mut self, cx: &mut Context<Self>) {
        match self.confirm.take() {
            Some(ConfirmDialog::RemoveRoot(root)) => self.archive_root(&root, cx),
            Some(ConfirmDialog::DeleteTask(session_id)) => self.delete_task(&session_id, cx),
            Some(ConfirmDialog::DeleteComputerTask { target, .. }) => {
                cx.emit(TaskActionRequest {
                    target,
                    action: TaskAction::Delete,
                });
            }
            Some(ConfirmDialog::DeleteTasks { targets }) => {
                cx.emit(BulkTaskDeleteRequest { targets });
            }
            Some(ConfirmDialog::Rewind {
                task,
                rows_epoch,
                row_seq,
                ..
            }) => {
                self.begin_rewind(task, rows_epoch, row_seq, cx);
            }
            None => {}
        }
        self.screen_focus_pending = true;
        cx.notify();
    }

    pub(super) fn confirm_copy(&self, dialog: &ConfirmDialog, cx: &gpui::App) -> ConfirmCopy {
        match dialog {
            ConfirmDialog::RemoveRoot(root) => {
                let name = self.sidebar.read(cx).root_name(root);
                ConfirmCopy {
                    title: self
                        .messages
                        .get("chat-remove-title", [("name", name.into())]),
                    body: tr("chat-remove-description"),
                    lines: Vec::new(),
                    detail: Some(root.clone()),
                    confirm_label: tr("chat-remove"),
                }
            }
            ConfirmDialog::DeleteTask(session_id) => {
                let title = self
                    .sessions
                    .iter()
                    .find(|session| &session.id == session_id)
                    .map(|session| session.title.clone())
                    .unwrap_or_else(|| session_id.clone());
                ConfirmCopy {
                    title: tr("chat-delete-title"),
                    body: tr("chat-delete-description"),
                    lines: Vec::new(),
                    detail: Some(title),
                    confirm_label: tr("chat-delete"),
                }
            }
            ConfirmDialog::DeleteComputerTask { title, .. } => ConfirmCopy {
                title: tr("chat-delete-title"),
                body: tr("chat-delete-description"),
                lines: Vec::new(),
                detail: Some(title.clone()),
                confirm_label: tr("chat-delete"),
            },
            ConfirmDialog::DeleteTasks { targets } => ConfirmCopy {
                title: tr("chat-delete-selected-tasks-title"),
                body: self.messages.get(
                    "chat-delete-selected-tasks-description",
                    [("count", targets.len().into())],
                ),
                lines: Vec::new(),
                detail: None,
                confirm_label: self.messages.get(
                    "chat-delete-selected-tasks",
                    [("count", targets.len().into())],
                ),
            },
            ConfirmDialog::Rewind {
                has_attachments,
                has_draft,
                ..
            } => {
                let mut lines = vec![tr("chat-rewind-actions-kept")];
                if *has_attachments {
                    lines.push(tr("chat-rewind-attachments"));
                }
                if *has_draft {
                    lines.push(tr("chat-rewind-draft-replaced"));
                }
                ConfirmCopy {
                    title: tr("chat-rewind-title"),
                    body: tr("chat-rewind-body"),
                    lines,
                    detail: None,
                    confirm_label: tr("chat-rewind"),
                }
            }
        }
    }

    /// Modal that confirms a project removal or a task deletion.
    pub(super) fn render_confirm(
        &self,
        dialog: &ConfirmDialog,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let copy = self.confirm_copy(dialog, cx);
        let button = |id: &'static str, label: gpui::SharedString, primary: bool| {
            if primary {
                widgets::danger_button(id)
            } else {
                widgets::secondary_button(id)
            }
            .py_1p5()
            .child(gpui::text!(label))
        };
        div()
            .id("confirm-backdrop")
            .absolute()
            .size_full()
            .top_0()
            .left_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.dismiss_confirm(cx);
            }))
            .child(widgets::dialog_scrim())
            .child(widgets::dialog_card(
                div()
                    .id("confirm-card")
                    .role(gpui::Role::Dialog)
                    .aria_label(copy.title.clone())
                    .when_some(self.dialog_focus.clone(), |card, focus| {
                        card.track_focus(&focus)
                    })
                    .key_context("Dialog")
                    .on_key_down(
                        cx.listener(
                            |this, event: &gpui::KeyDownEvent, _window, cx| match dialog_key(event)
                            {
                                Some(DialogKey::Confirm) => {
                                    this.accept_confirm(cx);
                                    cx.stop_propagation();
                                }
                                Some(DialogKey::Cancel) => {
                                    this.dismiss_confirm(cx);
                                    cx.stop_propagation();
                                }
                                None => {}
                            },
                        ),
                    )
                    .w(px(420.))
                    .p_5()
                    .rounded(theme::RADIUS_XL)
                    .shadow_lg()
                    .bg(gpui::rgb(theme::bg_elevated()))
                    .border_1()
                    .border_color(gpui::rgb(theme::border()))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .on_click(|_event, _window, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(gpui::rgb(theme::text_primary()))
                            .child(copy.title),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(gpui::rgb(theme::text_secondary()))
                            .child(copy.body),
                    )
                    .children(copy.lines.into_iter().map(|line| {
                        div()
                            .text_sm()
                            .text_color(gpui::rgb(theme::text_secondary()))
                            .child(line)
                    }))
                    .when_some(copy.detail, |this, detail| {
                        this.child(
                            div()
                                .text_xs()
                                .font_family(crate::assets::FONT_MONO)
                                .text_color(gpui::rgb(theme::text_muted()))
                                .child(detail),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                button("confirm-cancel", tr("chat-cancel"), false)
                                    .debug_selector(|| "confirm-cancel".to_string())
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        cx.stop_propagation();
                                        this.dismiss_confirm(cx);
                                    })),
                            )
                            .child(
                                button("confirm-ok", copy.confirm_label, true)
                                    .debug_selector(|| "confirm-ok".to_string())
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        cx.stop_propagation();
                                        this.accept_confirm(cx);
                                    })),
                            ),
                    ),
            ))
    }

    /// Drop the selection and everything the composer shows for it: the
    /// transcript, the side thread, and the queue. Questions stay queued
    /// per session.
    pub(super) fn leave_selected_session(&mut self, cx: &mut Context<Self>) {
        self.abandon_queue_edit(cx);
        self.loading_session = None;
        self.clear_selected_session_presentation(cx);
        self.switch_composer_draft(self.active_draft_target(), cx);
    }

    /// Move one task between active, settled, and archived. The service
    /// event updates the row; an archived selection moves to the newest
    /// live task in the same root.
    pub(super) fn set_session_state(
        &mut self,
        session_id: &str,
        state: AgentTaskState,
        cx: &mut Context<Self>,
    ) {
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let session_id = session_id.to_string();
        let changed_id = session_id.clone();
        self.call(
            async move {
                backend
                    .set_session_state(&user_id, &session_id, state)
                    .await
            },
            cx,
            move |this, result, cx| {
                match result {
                    Ok(session) => {
                        let root = session.project_root.clone();
                        this.upsert_session(session, cx);
                        if state == AgentTaskState::Archived
                            && this.selected_session.as_deref() == Some(&*changed_id)
                        {
                            this.leave_selected_session(cx);
                            let next = this
                                .sessions
                                .iter()
                                .find(|s| {
                                    s.state != AgentTaskState::Archived && s.project_root == root
                                })
                                .map(|s| s.id.clone());
                            if let Some(id) = next {
                                this.select_session(&id, cx);
                            }
                        }
                    }
                    Err(error) => this.notice = Some(error.into()),
                }
                cx.notify();
            },
        );
    }

    /// Delete one task for good. The runtime refuses while it runs, so
    /// the row leaves the list only after the backend says it is gone.
    pub(super) fn delete_task(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let session_id = session_id.to_string();
        let deleted_id = session_id.clone();
        self.call(
            async move { backend.delete_session(&user_id, &session_id).await },
            cx,
            move |this, result, cx| {
                match result {
                    Ok(()) => this.remove_session(&deleted_id, cx),
                    Err(error) => this.notice = Some(error.into()),
                }
                cx.notify();
            },
        );
    }

    /// Forget a task the backend no longer has. A deleted selection
    /// moves to the newest live task in the same root.
    pub(super) fn remove_session(&mut self, session_id: &str, cx: &mut Context<Self>) {
        self.discard_session_draft(session_id, cx);
        let sends: Vec<_> = self
            .sending_previews
            .iter()
            .filter(|(_, preview)| preview.session.as_deref() == Some(session_id))
            .map(|(id, _)| id.clone())
            .collect();
        self.discarded_sends.extend(sends.iter().cloned());
        for id in sends {
            self.cancel_attachment_send(&id, cx);
            self.attachment_uploads.remove(&id);
            self.sending_previews.remove(&id);
            self.discarded_sends.insert(id);
        }
        self.unresolved_sends
            .retain(|_, send| send.session != session_id);
        self.settings_store.remove_task(session_id);
        self.compacting_sessions.remove(session_id);
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.forget_tasks(&[session_id.to_owned()], cx)
        });
        let Some(index) = self
            .sessions
            .iter()
            .position(|session| session.id == session_id)
        else {
            return;
        };
        let removed = self.sessions.remove(index);
        self.mark_seen(session_id);
        self.timeline_revisions.remove(session_id);
        self.pending_questions
            .retain(|question| question.session_id != session_id);
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.forget_tasks(std::slice::from_ref(&removed.id), cx);
        });
        if self.selected_session.as_deref() == Some(session_id) {
            self.leave_selected_session(cx);
            let next = self
                .sessions
                .iter()
                .find(|s| {
                    s.state != AgentTaskState::Archived && s.project_root == removed.project_root
                })
                .map(|s| s.id.clone());
            if let Some(id) = next {
                self.select_session(&id, cx);
            }
        }
        self.sync_sidebar(cx);
    }

    /// Archive every task in a project and drop the project from the
    /// sidebar. The UI selects the next project when this one was current.
    pub(super) fn archive_root(&mut self, root: &str, cx: &mut Context<Self>) {
        if self.root_selecting {
            self.notice = Some(UiText::key("chat-wait-project"));
            cx.notify();
            return;
        }
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let path = root.to_string();
        let roots = self.sidebar.read(cx).navigation_roots();
        let fallback = roots
            .iter()
            .chain(self.recent_roots.iter().map(|root| &root.path))
            .chain(
                self.sessions
                    .iter()
                    .filter(|s| s.state != AgentTaskState::Archived)
                    .map(|s| &s.project_root),
            )
            .find(|candidate| candidate.as_str() != root)
            .cloned();
        let removed_task_ids: Vec<String> = self
            .sessions
            .iter()
            .filter(|s| s.state != AgentTaskState::Archived && s.project_root == root)
            .map(|s| s.id.clone())
            .collect();
        let removed = path.clone();
        let next_root = fallback.clone();
        self.call(
            async move { backend.archive_project_root(&user_id, path, fallback).await },
            cx,
            move |this, result, cx| {
                match result {
                    Ok(()) => {
                        this.recent_roots
                            .retain(|candidate| candidate.path != removed);
                        for session in &mut this.sessions {
                            if session.project_root == removed {
                                session.state = AgentTaskState::Archived;
                                this.completed_unread_sessions.remove(&session.id);
                                this.failed_unread_sessions.remove(&session.id);
                            }
                        }
                        this.sidebar.update(cx, |sidebar, cx| {
                            sidebar.forget_tasks(&removed_task_ids, cx);
                            sidebar.forget_project(&removed, cx);
                        });
                        let was_current = this.project_root.as_deref() == Some(&*removed);
                        if was_current {
                            this.leave_selected_session(cx);
                            this.set_project_context(next_root.clone(), cx);
                            this.new_session(cx);
                        }
                        this.sync_sidebar(cx);
                        if was_current && let Some(next) = next_root {
                            this.persist_project_root(next, true, cx);
                            this.refresh_sessions(cx);
                        } else {
                            this.refresh_roots(cx);
                        }
                    }
                    Err(error) => this.notice = Some(error.into()),
                }
                cx.notify();
            },
        );
    }
}

/// What a key press means to a modal dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DialogKey {
    Confirm,
    Cancel,
}

/// Enter confirms and Escape cancels; any modifier means neither.
fn dialog_key(event: &gpui::KeyDownEvent) -> Option<DialogKey> {
    let modifiers = &event.keystroke.modifiers;
    if modifiers.control || modifiers.alt || modifiers.platform || modifiers.shift {
        return None;
    }
    match event.keystroke.key.as_str() {
        "enter" => Some(DialogKey::Confirm),
        "escape" => Some(DialogKey::Cancel),
        _ => None,
    }
}
