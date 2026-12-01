//! Transient, computer-scoped task selection and its bulk action bar.
//!
//! Selection is presentation state: it never changes which transcript is open
//! and it is not persisted into account settings. Filtering and folding hide
//! rows without silently dropping their selection.

use super::*;

impl Sidebar {
    pub(in crate::ui::chat) fn selected_task_targets(&self) -> Vec<SidebarItemKey> {
        let mut targets = self.selected_tasks.iter().cloned().collect::<Vec<_>>();
        targets.sort_by(|a, b| a.computer.cmp(&b.computer).then_with(|| a.id.cmp(&b.id)));
        targets
    }

    pub(in crate::ui::chat) fn clear_task_selection(&mut self, cx: &mut Context<Self>) -> bool {
        if self.selected_tasks.is_empty() && self.selection_anchor.is_none() {
            return false;
        }
        self.selected_tasks.clear();
        self.selection_anchor = None;
        cx.notify();
        true
    }

    pub(in crate::ui::chat) fn forget_selected_task(
        &mut self,
        target: &SidebarItemKey,
        cx: &mut Context<Self>,
    ) {
        let removed = self.selected_tasks.remove(target);
        if self.selection_anchor.as_ref() == Some(target) {
            self.selection_anchor = None;
        }
        if removed {
            cx.notify();
        }
    }

    fn visible_task_selection_targets(&self) -> Vec<Arc<SidebarItemKey>> {
        self.entries
            .iter()
            .filter_map(|entry| match *entry {
                SidebarEntry::Task(task) => self
                    .rows
                    .get(task.session)
                    .map(|row| row.selection_key.clone()),
                SidebarEntry::OtherTask(index) => {
                    self.other_tasks.get(index).map(|task| task.target.clone())
                }
                _ => None,
            })
            .collect()
    }

    fn toggle_task_selection(
        &mut self,
        target: Arc<SidebarItemKey>,
        range: bool,
        cx: &mut Context<Self>,
    ) {
        if range && let Some(anchor) = self.selection_anchor.clone() {
            let visible = self.visible_task_selection_targets();
            let start = visible
                .iter()
                .position(|candidate| candidate.as_ref() == &anchor);
            let end = visible.iter().position(|candidate| candidate == &target);
            if let (Some(start), Some(end)) = (start, end) {
                let range = start.min(end)..=start.max(end);
                let changed = visible[range.clone()]
                    .iter()
                    .any(|target| !self.selected_tasks.contains(target.as_ref()));
                for target in &visible[range.clone()] {
                    self.selected_tasks.insert(target.as_ref().clone());
                }
                if changed {
                    self.popup.close(cx);
                    cx.notify();
                }
                return;
            }
        }

        if !self.selected_tasks.insert(target.as_ref().clone()) {
            self.selected_tasks.remove(target.as_ref());
        }
        self.selection_anchor = if self.selected_tasks.is_empty() {
            None
        } else {
            Some(target.as_ref().clone())
        };
        self.close_popups(cx);
        cx.notify();
    }

    /// Returns true when this click belongs to task selection rather than
    /// opening its transcript. Once any task is selected, plain clicks toggle
    /// until the selection is cleared, matching a native selection mode.
    pub(super) fn task_selection_click(
        &mut self,
        target: &Arc<SidebarItemKey>,
        event: &gpui::ClickEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let modifiers = event.modifiers();
        if !(modifiers.control
            || modifiers.platform
            || modifiers.shift
            || !self.selected_tasks.is_empty())
        {
            return false;
        }
        self.toggle_task_selection(target.clone(), modifiers.shift, cx);
        true
    }

    /// GPUI reports a touch long-press as secondary activation. Right mouse
    /// clicks retain their existing behavior; only the touch gesture selects.
    pub(super) fn task_selection_long_press(
        &mut self,
        target: &Arc<SidebarItemKey>,
        event: &gpui::ClickEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(event, gpui::ClickEvent::Touch(touch) if touch.long_press) {
            return false;
        }
        self.toggle_task_selection(target.clone(), false, cx);
        true
    }

    pub(super) fn selection_checkbox(
        &self,
        row: &SidebarRow,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> crate::ui::motion::HoverBackground {
        let target = row.selection_key.clone();
        let key_target = row.selection_key.clone();
        let selecting = !self.selected_tasks.is_empty();
        let id = row.selection_id.clone();
        div()
            .debug_selector(|| row.selection_id.to_string())
            .id(id)
            .role(gpui::Role::CheckBox)
            .aria_label(tr("chat-select-task"))
            .focusable()
            .focus_visible(widgets::focus_ring)
            .on_key_down(
                cx.listener(move |this, event: &gpui::KeyDownEvent, _window, cx| {
                    if matches!(event.keystroke.key.as_str(), " " | "space" | "enter") {
                        cx.stop_propagation();
                        this.toggle_task_selection(
                            key_target.clone(),
                            event.keystroke.modifiers.shift,
                            cx,
                        );
                    }
                }),
            )
            .aria_toggled(if selected {
                gpui::Toggled::True
            } else {
                gpui::Toggled::False
            })
            .absolute()
            .left(px(5.))
            .top_0()
            .bottom_0()
            // Keep the pointer target comfortable without filling the whole
            // row-height slot with the stronger selected accent.
            .w(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .opacity(if selecting || selected { 1. } else { 0. })
            .group_hover(row.group.clone(), |style| style.opacity(1.))
            .hover_bg(theme::overlay_hover())
            .hover(|style| style.cursor_pointer())
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, _window, cx| {
                    cx.stop_propagation();
                    this.toggle_task_selection(target.clone(), event.modifiers().shift, cx);
                }),
            )
            .child(widgets::checkbox_mark(selected))
    }

    pub(super) fn render_selection_bar(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let count = self.selected_tasks.len();
        let count_label = self
            .messages
            .get("chat-selected-task-count", [("count", count.into())]);
        div()
            .id("task-selection-bar")
            .debug_selector(|| "task-selection-bar".to_string())
            .flex_none()
            .mx_2()
            .mb_2()
            .p_2()
            .gap_2()
            .rounded(ROW_RADIUS)
            .bg(gpui::rgb(theme::bg_sidebar_row_selected()))
            .flex()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(gpui::rgb(theme::text_sidebar()))
                    .child(gpui::text!(count_label)),
            )
            .child(
                widgets::danger_button("delete-selected-tasks")
                    .debug_selector(|| "delete-selected-tasks".to_string())
                    .py_1()
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        let targets = this.selected_task_targets();
                        if !targets.is_empty() {
                            cx.emit(SidebarEvent::ConfirmTasksDelete { targets });
                        }
                    }))
                    .child(gpui::text!(tr("chat-delete"))),
            )
            .child(
                widgets::ghost_button("clear-task-selection")
                    .debug_selector(|| "clear-task-selection".to_string())
                    .aria_label(tr("chat-clear-task-selection"))
                    .p_1()
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.clear_task_selection(cx);
                    }))
                    .child(icon("x", px(14.), theme::text_secondary())),
            )
    }

    #[cfg(test)]
    pub(in crate::ui::chat) fn select_task_target_for_test(
        &mut self,
        target: Arc<SidebarItemKey>,
        range: bool,
        cx: &mut Context<Self>,
    ) {
        self.toggle_task_selection(target, range, cx);
    }
}
