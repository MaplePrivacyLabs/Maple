use super::*;

impl View<'_, '_> {
    pub(super) fn details(&self, state: &Snapshot, info: Option<&Details>) -> Div {
        let bar =
            self.bar()
                .child(self.back("settings-back", Press::Back))
                .child(self.action(
                    div().flex().items_center().justify_center().child(
                        icon!("rotate-cw", 17.).text_color(rgb(self.palette.card.secondary)),
                    ),
                    self.label("settings-refresh"),
                    Press::Details,
                ));
        let mut body = self
            .stack()
            .child(self.heading("ios-task-details"))
            .child(self.host_name());
        if let Some(alert) = self.alert() {
            body = body.child(alert);
        }
        if let Some(info) = info {
            let title = if self.remote.next_model.is_some() {
                "ios-next-model"
            } else {
                "chat-model"
            };
            let mut model = self.card().gap_2().child(self.hint(title));
            if let Some(id) = &info.model {
                model = model.child(self.text(id.clone()).font_weight(FontWeight::SEMIBOLD));
            }
            if state.can_send && state.run().is_none() && !state.unresolved {
                model =
                    model.child(self.button("ios-task-change-model", Press::SelectModel, false));
            }
            body = body.child(model);
            if let Some((used, limit)) = info.usage {
                let fraction = (used as f32 / limit as f32).min(1.);
                body = body.child(
                    self.card()
                        .gap_2()
                        .child(self.hint("ios-task-usage"))
                        .child(
                            self.text(format!(
                                "{} / {} {}",
                                grouped(used),
                                grouped(limit),
                                self.label("ios-task-tokens")
                            ))
                            .text_sm(),
                        )
                        .child(
                            div()
                                .h(px(5.))
                                .rounded_full()
                                .bg(rgb(self.palette.pill))
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui::relative(fraction))
                                        .rounded_full()
                                        .bg(rgb(ACCENT)),
                                ),
                        ),
                );
            }
            let mut effort = self.card().gap_2().child(self.hint("chat-effort"));
            if let (Some(model), Some(thinking)) = (&info.model, &info.thinking) {
                if thinking.levels.len() <= 1 {
                    let label = if thinking.current == "off" {
                        "chat-thinking-unsupported"
                    } else {
                        level_label(&thinking.current)
                    };
                    effort = effort.child(self.text(self.label(label)).text_sm());
                } else {
                    let mut choices = div().flex().flex_wrap().gap_2();
                    for choice in &thinking.levels {
                        let label = level_label(choice);
                        if label != "chat-thinking-unavailable" {
                            choices = choices.child(self.button(
                                label,
                                Press::Effort(model.clone(), choice.clone()),
                                choice == &thinking.current,
                            ));
                        }
                    }
                    effort = effort.child(choices);
                    if let Some(level) = &thinking.recommended
                        && level != &thinking.current
                        && thinking.levels.contains(level)
                    {
                        effort = effort.child(self.button(
                            "chat-effort-reset",
                            Press::Effort(model.clone(), level.clone()),
                            false,
                        ));
                    }
                }
            } else {
                effort = effort.child(self.hint("chat-thinking-unavailable"));
            }
            body = body.child(effort);
            let mut agents = self.card().gap_2().child(self.hint("chat-subagents"));
            match &info.children {
                Some(children) if children.is_empty() => {
                    agents = agents.child(self.text(self.label("ios-task-inactive")).text_sm())
                }
                Some(children) => {
                    for child in children {
                        agents = agents.child(self.text(child.task.clone()).text_sm());
                        if let Some(activity) = &child.activity {
                            agents = agents.child(
                                self.text(activity.clone())
                                    .text_xs()
                                    .text_color(rgb(self.palette.card.secondary)),
                            );
                        }
                    }
                }
                None => agents = agents.child(self.hint("ios-task-unavailable")),
            }
            body = body.child(agents);
        } else if self.remote.issue.is_none() {
            body = body.child(self.hint("ios-task-inspecting"));
        }
        self.page()
            .child(bar)
            .child(self.scroll("remote-details").child(body))
    }
}

// Counts are validated as non-negative by the worker. Match the English
// desktop catalog's exact balances, including million-token context windows.
fn grouped(value: i64) -> String {
    let mut digits = value.to_string();
    let mut remaining = digits.len();
    while remaining > 3 {
        remaining -= 3;
        digits.insert(remaining, ',');
    }
    digits
}

fn level_label(level: &str) -> &'static str {
    match level {
        "off" => "chat-thinking-off",
        "minimal" => "chat-thinking-minimal",
        "low" => "chat-thinking-low",
        "medium" => "chat-thinking-medium",
        "high" => "chat-thinking-high",
        "xhigh" => "chat-thinking-xhigh",
        "max" => "chat-thinking-max",
        _ => "chat-thinking-unavailable",
    }
}
