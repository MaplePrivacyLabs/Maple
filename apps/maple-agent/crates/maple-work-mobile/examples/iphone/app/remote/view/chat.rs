use super::*;
use maple_work_mobile::tasks::{TaskDetail, TimelineItem};
use std::sync::Arc;

enum Transcript {
    Live(Arc<TaskDetail>),
    Earlier(Arc<[TimelineItem]>),
}

impl View<'_, '_> {
    pub(super) fn chat(&self, state: &Snapshot, detail: &Arc<TaskDetail>) -> Div {
        let p = self.palette;
        let bar = self
            .bar()
            .child(self.back("chat-tasks", Press::Projects))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex_none()
                            .size(px(7.))
                            .rounded_full()
                            .bg(rgb(0x4cb887)),
                    )
                    .child(
                        self.text(self.remote.peer.name.clone())
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(p.card.secondary)),
                    ),
            )
            .child(
                div().flex().items_center().child(self.refresh()).child(
                    self.action(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon!("ellipsis", 20.).text_color(rgb(p.card.secondary))),
                        self.label("ios-task-details"),
                        Press::Details,
                    ),
                ),
            );
        let task = &detail.session;
        let title: SharedString = if task.title.is_empty() {
            self.label("chat-new-task")
        } else {
            task.title.clone().into()
        };
        let mut header = div()
            .flex()
            .flex_col()
            .flex_none()
            .px_4()
            .pt_3()
            .pb_2()
            .gap_1()
            .child(
                self.text(title)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_lg()
                    .truncate(),
            );
        let status = if state.question().is_some() {
            "ios-task-waiting"
        } else if state.run().is_some() {
            "ios-task-running"
        } else {
            "ios-task-idle"
        };
        let mut labels = div()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(rgb(p.card.secondary))
            .child(self.text(self.label(status)).flex_none());
        if let Some(model) = self.remote.next_model.as_ref().or(task.model.as_ref()) {
            let model = if self.remote.next_model.is_some() {
                format!("{} · {model}", self.label("ios-next-model"))
            } else {
                model.clone()
            };
            labels = labels
                .child(div().size(px(3.)).rounded_full().bg(rgb(p.card.muted)))
                .child(self.text(model).min_w_0().truncate());
        }
        header = header.child(labels);
        let mut page = self.page().child(bar).child(header);
        if detail.before.is_some()
            && detail
                .store_incarnation
                .as_ref()
                .is_some_and(|id| !id.is_empty())
        {
            page = page.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(self.button("ios-task-earlier", Press::Older, false)),
            );
        }
        if detail.timeline.is_empty() {
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(icon!("maple-square-mark", 29.).text_color(rgb(p.card.muted)))
                    .child(self.hint("ios-task-empty")),
            );
        } else {
            page = page.child(self.timeline(
                Transcript::Live(detail.clone()),
                &self.remote.rows,
                &self.remote.list,
            ));
        }
        let mut footer = div()
            .flex()
            .flex_col()
            .flex_none()
            .px_4()
            .pt_2()
            .pb_2()
            .gap_2()
            .border_t_1()
            .border_color(rgb(p.card.divider));
        if let Some(alert) = self.alert() {
            footer = footer.child(alert);
        }
        if state.unresolved {
            footer = footer
                .child(self.hint("ios-task-pending"))
                .child(self.button("ios-task-check", Press::Resolve, false));
        } else if let Some(Event::Question {
            request_id,
            questions,
            ..
        }) = state.question()
        {
            let key = if questions.iter().any(|q| q.permission.is_some()) {
                "ios-task-review"
            } else {
                "chat-question-label"
            };
            footer = footer.child(self.button(key, Press::Review(request_id.clone()), true));
        } else if state.can_send {
            let field = self.field("ios-task-message");
            let mut controls = div().flex().items_center().gap_2().child(field);
            if let Some(run) = state.run() {
                controls = controls
                    .child(self.button("ios-task-steer", Press::Steer(run.into()), false))
                    .child(self.button("ios-task-enqueue", Press::Send, true));
            } else {
                controls = controls.child(
                    self.action(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(rgb(ACCENT))
                            .text_color(rgb(INK))
                            .child(icon!("arrow-up", 21.).text_color(rgb(INK))),
                        self.label("chat-send"),
                        Press::Send,
                    ),
                );
            }
            footer = footer.child(controls);
        } else {
            footer = footer.child(self.hint("ios-host-incompatible"));
        }
        let mut tools = div().flex().items_center().justify_between().gap_2();
        if state.can_send {
            let mode = self.label(mode(task.permission_mode));
            tools = tools.child(
                self.action(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_sm()
                        .text_color(rgb(p.card.secondary))
                        .child(
                            icon!("shield-check", 17.).text_color(rgb(self.palette.card.secondary)),
                        )
                        .child(gpui::text!(mode.clone()))
                        .child(
                            icon!("chevron-down", 14.).text_color(rgb(self.palette.card.secondary)),
                        ),
                    format!("{} · {mode}", self.label("chat-mode")),
                    Press::Modes,
                ),
            );
        }
        if !detail.queue.items.is_empty() {
            let queue: SharedString = format!(
                "{} · {}",
                self.label("ios-task-queued"),
                detail.queue.items.len()
            )
            .into();
            tools = tools.child(
                self.action(
                    div()
                        .flex()
                        .items_center()
                        .text_sm()
                        .text_color(rgb(ACCENT))
                        .child(gpui::text!(queue.clone())),
                    queue,
                    Press::Queue,
                ),
            );
        }
        if let Some(run) = state.run() {
            tools = tools.child(self.button("chat-stop", Press::Stop(run.into()), false));
        } else if let Some(notice) = state.notice
            && !state.unresolved
        {
            tools = tools.child(
                self.text(self.label(notice_label(notice)))
                    .text_xs()
                    .text_color(rgb(p.card.muted))
                    .truncate(),
            );
        }
        page.child(footer.child(tools))
    }

    pub(super) fn queue(&self, state: &Snapshot) -> Div {
        let bar = self
            .bar()
            .child(self.back("settings-back", Press::Back))
            .child(self.refresh());
        let mut body = self
            .stack()
            .child(self.heading("ios-task-queue"))
            .child(self.host_name());
        if let Some(alert) = self.alert() {
            body = body.child(alert);
        }
        if let Some(detail) = state.chat() {
            let revision = detail.queue.revision;
            if detail.queue.items.is_empty() {
                body = body.child(self.hint("ios-task-queue-empty"));
            }
            for item in &detail.queue.items {
                if item.session_id != detail.session.id {
                    continue;
                }
                let id = &item.queue_id;
                let mut card = self.card().child(self.text(item.text.clone()));
                if detail.queue_previews.contains(id) {
                    card = card.child(self.hint("ios-task-shortened"));
                }
                if !item.attachments.is_empty() {
                    card = card.child(self.hint("ios-task-queued-files"));
                }
                if state.can_send && !state.unresolved {
                    let mut row = div().flex().items_center().gap_2();
                    if let Some(run) = state.run()
                        && state.question().is_none()
                    {
                        row = row.child(self.button(
                            "ios-task-steer",
                            Press::SteerQueued {
                                id: id.clone(),
                                run: run.into(),
                                revision,
                            },
                            true,
                        ));
                    }
                    card = card.child(row.child(self.button(
                        "ios-task-remove",
                        Press::RemoveQueued {
                            id: id.clone(),
                            revision,
                        },
                        false,
                    )));
                }
                body = body.child(card);
            }
        }
        self.page()
            .child(bar)
            .child(self.scroll("remote-queue").child(body))
    }

    pub(super) fn history(
        &self,
        state: &Snapshot,
        page: &History,
        rows: &Rc<Vec<live::Row>>,
        list: &ListState,
    ) -> Div {
        let mut bar = self.bar().child(self.back("ios-task-live", Press::Back));
        if state.question().is_some() {
            bar = bar.child(self.hint("ios-task-waiting"));
        } else if state.run().is_some() {
            bar = bar.child(self.hint("ios-task-running"));
        }
        let mut body = self.page().child(bar).child(
            div()
                .flex()
                .flex_col()
                .px_4()
                .py_2()
                .gap_1()
                .child(
                    self.text(self.label("ios-task-earlier"))
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(self.host_name()),
        );
        if let Some(alert) = self.alert() {
            body = body.child(alert);
        }
        let mut controls = self.bar();
        if page.has_older() {
            controls = controls.child(self.button("ios-task-older", Press::Older, false));
        }
        if page.has_newer() {
            controls = controls.child(self.button("ios-task-newer", Press::Newer, false));
        }
        body.child(self.timeline(Transcript::Earlier(page.items.clone()), rows, list))
            .child(controls)
    }

    fn timeline(
        &self,
        source: Transcript,
        rows: &Rc<Vec<live::Row>>,
        list: &ListState,
    ) -> Stateful<Div> {
        let p = self.palette;
        let styles = RowStyle {
            user: p.pill,
            subtle: p.card.secondary,
            muted: p.card.muted,
            agent: self.label("ios-task-maple"),
            thinking: self.label("ios-task-thinking"),
            tool: self.label("ios-task-tool"),
            shortened: self.label("ios-task-shortened"),
        };
        let rows = rows.clone();
        self.labels
            .borrow_mut()
            .extend(rows.iter().map(|row| row.label.clone()));
        let list = gpui::list(list.clone(), move |ix, _, _| {
            let items = match &source {
                Transcript::Live(detail) => detail.timeline.as_slice(),
                Transcript::Earlier(items) => items.as_ref(),
            };
            let (Some(item), Some(row)) = (items.get(ix), rows.get(ix)) else {
                return div().into_any_element();
            };
            styles
                .render(item, &row.label, row.text.clone())
                .into_any_element()
        })
        .size_full();
        div()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(list)
            .id("remote-history")
            .on_click(self.cx.listener(|this, _, _, _| {
                if let Some(field) = this.remote.as_ref().and_then(|r| r.field.as_ref()) {
                    field.dismiss();
                }
            }))
    }
}

struct RowStyle {
    user: u32,
    subtle: u32,
    muted: u32,
    agent: SharedString,
    thinking: SharedString,
    tool: SharedString,
    shortened: SharedString,
}

impl RowStyle {
    fn render(&self, item: &TimelineItem, metadata: &Label, body: SharedString) -> Div {
        let user = item.role.as_deref() == Some("user");
        let mut row = div()
            .flex()
            .flex_col()
            .px_4()
            .py_2()
            .gap_1()
            .text_sm()
            .line_height(px(21.));
        if item.item_type == "message" && user {
            row = row.items_end().child(
                div()
                    .max_w(gpui::relative(0.92))
                    .rounded(px(18.))
                    .px_4()
                    .py_3()
                    .bg(rgb(self.user))
                    .child(metadata.marker(&body))
                    .child(gpui::text!(body)),
            );
        } else if item.item_type == "message" {
            row = row
                .child(metadata.marker(&format!("{}. {body}", self.agent)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(self.subtle))
                        .child(icon!("maple-square-mark", 15.).text_color(rgb(self.muted)))
                        .child(gpui::text!(self.agent.clone())),
                )
                .child(div().child(gpui::text!(body)));
        } else if item.item_type == "thinking" {
            row = row.child(metadata.marker(&self.thinking)).child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(self.muted))
                    .child(icon!("brain", 15.).text_color(rgb(self.muted)))
                    .child(gpui::text!(self.thinking.clone())),
            );
        } else {
            let label = item
                .title
                .as_deref()
                .filter(|t| !t.is_empty())
                .or(item.role.as_deref())
                .unwrap_or(&self.tool);
            let detail = item
                .status
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|status| format!("{label}  ·  {status}"))
                .unwrap_or_else(|| label.to_owned());
            row = row
                .text_color(rgb(self.subtle))
                .child(metadata.marker(&format!("{detail} {body}")))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .child(icon!("wrench", 15.).text_color(rgb(self.muted)))
                        .child(detail),
                );
            if !body.is_empty() {
                row = row.child(div().text_sm().child(gpui::text!(body)));
            }
        }
        if item.truncated.is_some() {
            row = row.child(
                div()
                    .text_xs()
                    .text_color(rgb(self.muted))
                    .child(gpui::text!(self.shortened.clone())),
            );
        }
        row
    }
}

fn notice_label(notice: Notice) -> &'static str {
    match notice {
        Notice::Sent => "ios-task-sent",
        Notice::Queued => "ios-task-queued",
        Notice::Steered => "ios-task-steered",
        Notice::Removed => "ios-task-removed",
        Notice::Changed => "ios-task-changed",
        Notice::NotSent => "ios-task-unsent",
        Notice::Interrupted => "ios-task-interrupted",
        Notice::Refused => "ios-task-refused",
        Notice::Cancelled => "ios-task-stopped",
        Notice::Answered => "ios-task-answered",
        Notice::RequestClosed => "ios-task-request-closed",
        Notice::Updated => "ios-task-updated",
        Notice::Pending => "ios-task-pending",
    }
}
