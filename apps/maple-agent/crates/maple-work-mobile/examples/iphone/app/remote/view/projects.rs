use super::*;
use maple_work_mobile::tasks::{GroupPage, Section, TaskSummary};

fn project_name<'a>(display: Option<&'a str>, root: &'a str) -> &'a str {
    display.filter(|name| !name.is_empty()).unwrap_or_else(|| {
        root.rsplit(['/', '\\'])
            .find(|part| !part.is_empty())
            .unwrap_or(root)
    })
}

impl View<'_, '_> {
    pub(super) fn projects(&self, state: &Snapshot, groups: &GroupPage) -> Div {
        let p = self.palette;
        let bar = self
            .bar()
            .child(self.back("ios-host-computers", Press::Computers))
            .child(self.refresh());
        let mut body = self.stack().child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(46.))
                        .rounded(px(15.))
                        .bg(rgb(p.pill))
                        .child(icon!("monitor", 23.).text_color(rgb(self.palette.card.secondary))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .gap_1()
                        .child(
                            self.text(self.remote.peer.name.clone())
                                .text_xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate(),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().size(px(7.)).rounded_full().bg(rgb(0x4cb887)))
                                .child(
                                    self.text(format!(
                                        "{}  ·  {}",
                                        self.label("ios-host-live"),
                                        self.remote.suffix
                                    ))
                                    .text_xs()
                                    .text_color(rgb(p.card.secondary)),
                                ),
                        ),
                ),
        );
        if let Some(alert) = self.alert() {
            body = body.child(alert);
        }
        if state.unresolved {
            body = body.child(self.hint("ios-task-pending")).child(self.button(
                "ios-task-check",
                Press::Resolve,
                false,
            ));
        }
        if groups.groups.is_empty() {
            body = body.child(self.hint("ios-host-empty"));
        }
        for group in &groups.groups {
            let project = &group.project;
            let name = project_name(project.display_name.as_deref(), &project.root).to_string();
            let mut header = div()
                .flex()
                .items_center()
                .gap_2()
                .child(icon!("folder", 17.).text_color(rgb(p.card.secondary)))
                .child(
                    self.text(name.clone())
                        .font_weight(FontWeight::SEMIBOLD)
                        .min_w_0()
                        .flex_1()
                        .truncate(),
                );
            if !project.truncated && state.can_send {
                header = header.child(
                    self.action(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .child(icon!("plus", 20.).text_color(rgb(self.palette.card.secondary))),
                        format!("{} · {name}", self.label("chat-new-task")),
                        Press::Models(project.root.clone()),
                    ),
                );
            }
            let mut section = self.card().gap_1().py_2().child(header);
            if group.tasks.is_empty() {
                section = section.child(self.hint("ios-project-empty").pb_3());
            }
            for task in &group.tasks {
                section = section.child(self.row(state, task));
            }
            for (section_id, cursor, label) in [
                (Section::Active, &group.more.active, "ios-task-more-active"),
                (
                    Section::Settled,
                    &group.more.settled,
                    "ios-task-more-completed",
                ),
            ] {
                if cursor.is_some() {
                    section = section.child(self.button(
                        label,
                        Press::More(project.root.clone(), section_id),
                        false,
                    ));
                }
            }
            body = body.child(section);
        }
        if groups.next_cursor.is_some() {
            body = body.child(self.button("ios-project-more", Press::Next, false));
        }
        body = body.child(div().flex().justify_center().pt_2().child(self.button(
            "ios-host-forget",
            Press::Forget,
            false,
        )));
        self.page()
            .child(bar)
            .child(self.scroll("remote-projects").child(body))
    }

    fn row(&self, state: &Snapshot, task: &TaskSummary) -> Stateful<Div> {
        let running = state
            .navigation
            .runtime_status
            .active_runs
            .contains_key(&task.uuid);
        let waiting = state
            .navigation
            .pending_questions
            .iter()
            .any(|e| matches!(e,Event::Question{session_id,..} if session_id==&task.uuid));
        let subtitle = if waiting {
            self.label("ios-task-waiting")
        } else if running {
            self.label("ios-task-running")
        } else if let Some(model) = &task.model {
            model.clone().into()
        } else {
            self.label("ios-task-idle")
        };
        let title: SharedString = if task.title.is_empty() {
            self.label("chat-new-task")
        } else {
            task.title.clone().into()
        };
        let p = self.palette;
        self.action(
            div()
                .flex()
                .items_center()
                .gap_3()
                .py_3()
                .border_t_1()
                .border_color(rgb(p.card.divider))
                .child(
                    div()
                        .size(px(8.))
                        .rounded_full()
                        .flex_none()
                        .bg(rgb(if waiting {
                            ACCENT
                        } else if running {
                            0x4cb887
                        } else {
                            p.card.border
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .truncate()
                                .child(gpui::text!(title.clone())),
                        )
                        .child(
                            div()
                                .text_xs()
                                .truncate()
                                .text_color(rgb(p.card.muted))
                                .child(gpui::text!(subtitle.clone())),
                        ),
                )
                .child(icon!("chevron-right", 15.).text_color(rgb(p.card.muted))),
            format!("{title} · {subtitle}"),
            Press::Open(task.uuid.clone()),
        )
    }

    pub(super) fn models(&self, target: &ModelTarget, models: &[String]) -> Div {
        let bar = self.bar().child(self.back("settings-back", Press::Back));
        let mut body = match target {
            ModelTarget::Project(root) => self
                .stack()
                .child(self.heading("chat-new-task"))
                .child(self.host_name())
                .child(
                    self.text(root.clone())
                        .text_sm()
                        .text_color(rgb(self.palette.card.secondary)),
                )
                .child(self.hint("ios-task-select-model")),
            ModelTarget::NextTurn(_) => self
                .stack()
                .child(self.heading("chat-model"))
                .child(self.host_name())
                .child(self.hint("ios-next-model-help")),
        };
        if let Some(alert) = self.alert() {
            body = body.child(alert);
        }
        for model in models {
            body = body.child(
                self.action(
                    self.card()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(div().flex_1().min_w_0().text_sm().child(model.clone()))
                        .child(
                            icon!("chevron-right", 17.)
                                .text_color(rgb(self.palette.card.secondary)),
                        ),
                    model.clone(),
                    match target {
                        ModelTarget::Project(root) => Press::Create(root.clone(), model.clone()),
                        ModelTarget::NextTurn(task) => {
                            Press::PickModel(task.clone(), model.clone())
                        }
                    },
                ),
            );
        }
        self.page()
            .child(bar)
            .child(self.scroll("remote-models").child(body))
    }
}
