use super::*;
use maple_work_mobile::tasks::{PermissionDecision, PermissionPrompt};

impl View<'_, '_> {
    pub(super) fn modes(&self, state: &Snapshot) -> Div {
        let bar = self.bar().child(self.back("settings-back", Press::Back));
        let mut body = self
            .stack()
            .child(self.heading("chat-mode"))
            .child(self.host_name());
        if let Some(chat) = state.chat() {
            let current = chat.session.permission_mode;
            body = body.child(
                self.text(chat.session.title.clone())
                    .font_weight(FontWeight::MEDIUM),
            );
            if let Some(alert) = self.alert() {
                body = body.child(alert);
            }
            if matches!(self.remote.pane, Pane::ConfirmFull) {
                body = body
                    .child(self.hint("ios-task-confirm-full"))
                    .child(self.button(
                        "ios-task-use-full",
                        Press::Choose(PermissionMode::FullAccess),
                        true,
                    ))
                    .child(self.button("settings-settings-cancel", Press::Back, false));
            } else {
                for (choice, note) in [
                    (PermissionMode::ReadOnly, "chat-mode-read-only-note"),
                    (PermissionMode::Auto, "chat-mode-auto-note"),
                    (PermissionMode::FullAccess, "chat-mode-full-access-note"),
                ] {
                    let title = self.label(mode(choice));
                    let help = self.label(note);
                    let card = self
                        .card()
                        .gap_1()
                        .when(choice == current, |c| c.border_color(rgb(ACCENT)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(gpui::text!(title.clone()))
                                .when(choice == current, |r| {
                                    r.child(
                                        icon!("check", 18.)
                                            .text_color(rgb(self.palette.card.secondary)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(self.palette.card.secondary))
                                .child(gpui::text!(help.clone())),
                        );
                    body = body.child(self.action(
                        card,
                        format!("{title}. {help}"),
                        Press::Choose(choice),
                    ));
                }
            }
        }
        self.page()
            .child(bar)
            .child(self.scroll("remote-modes").child(body))
    }

    pub(super) fn review(&self, state: &Snapshot, review: &Review) -> Div {
        let bar = self.bar().child(self.back("settings-back", Press::Back));
        let mut body = self.stack().child(self.host_name());
        if let Some(chat) = state.chat() {
            body = body.child(
                self.text(chat.session.title.clone())
                    .font_weight(FontWeight::SEMIBOLD),
            );
        }
        if let Some(alert) = self.alert() {
            body = body.child(alert);
        }
        if let Some(Event::Question {
            questions,
            request_id,
            ..
        }) = state.question()
            && request_id == &review.request
            && let Some(q) = questions.get(review.step)
        {
            if let Some(prompt) = &q.permission
                && questions.len() == 1
                && q.id == "permission"
            {
                body = body.child(self.permission(
                    request_id,
                    prompt,
                    state.proposed_write(request_id),
                ));
            } else if questions
                .iter()
                .all(|q| q.permission.is_none() && q.id != "permission")
            {
                body = body
                    .child(self.heading("chat-question-label"))
                    .child(
                        self.text(q.header.clone())
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(self.text(q.question.clone()).text_sm().line_height(px(22.)));
                for (n, choice) in q.options.iter().enumerate() {
                    let selected = review.selections[review.step].contains(&choice.label);
                    let option = self
                        .card()
                        .gap_1()
                        .when(selected, |card| card.border_color(rgb(ACCENT)))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .items_center()
                                .child(div().flex_1().child(choice.label.clone()))
                                .when(selected, |row| {
                                    row.child(
                                        icon!("check", 18.)
                                            .text_color(rgb(self.palette.card.secondary)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(self.palette.card.secondary))
                                .child(choice.description.clone()),
                        );
                    body = body.child(self.action(
                        option,
                        format!("{} · {}", choice.label, choice.description),
                        Press::Option(n),
                    ));
                }
                body = body.child(div().flex().child(self.field("ios-task-custom-answer")));
                if review.step > 0 {
                    body = body.child(self.button("ios-task-previous", Press::Previous, false));
                }
                body = body.child(self.button(
                    if review.step + 1 == questions.len() {
                        "ios-task-answer"
                    } else {
                        "ios-task-next"
                    },
                    Press::Answer,
                    true,
                ));
            } else {
                body = body.child(self.hint("ios-task-review-on-mac"))
            }
        } else {
            body = body.child(self.hint("ios-task-changed"))
        }
        self.page()
            .child(bar)
            .child(self.scroll("remote-question").child(body))
    }

    fn permission(&self, id: &str, prompt: &PermissionPrompt, proposed: Option<&str>) -> Div {
        let mut section = self.card().child(self.heading("chat-permission-label"));
        if let Some(mode_value) = prompt.mode {
            section = section.child(
                self.text(format!(
                    "{}  ·  {}",
                    prompt.tool,
                    self.label(mode(mode_value))
                ))
                .text_sm()
                .font_weight(FontWeight::MEDIUM),
            );
        }
        if let Some(agent) = &prompt.subagent {
            section = section.child(
                self.text(format!(
                    "{}  ·  {}",
                    self.label("ios-task-agent"),
                    agent.name
                ))
                .text_sm(),
            );
        }
        let reason = match prompt.reason.as_str() {
            "secrets" => "chat-permission-reason-secrets",
            "secretsLeaving" => "chat-permission-reason-secrets-leaving",
            "sendsOut" => "chat-permission-reason-sends-out",
            "remoteCode" => "chat-permission-reason-remote-code",
            "rewritesHistory" => "chat-permission-reason-rewrites-history",
            "discardsWork" => "chat-permission-reason-discards-work",
            "disablesSafeguards" => "chat-permission-reason-disables-safeguards",
            "destructive" => "chat-permission-reason-destructive",
            "changesProject" => "chat-permission-reason-changes-project",
            "changesOutsideProject" => "chat-permission-reason-changes-outside-project",
            "uncertain" => "chat-permission-reason-uncertain",
            "unavailable" => "chat-permission-reason-unavailable",
            "tooLong" => "chat-permission-reason-too-long",
            _ => "ios-task-review-on-mac",
        };
        section = section.child(self.hint(reason)).child(
            self.text(prompt.action.clone())
                .font_family("Menlo")
                .text_sm()
                .line_height(px(20.))
                .p_3()
                .rounded(px(10.))
                .bg(rgb(self.palette.input)),
        );
        // The Mac's action may be just a path. Identify it as a summary.
        if prompt.has_reviewable_action() {
            section = match proposed {
                Some("") => section.child(self.hint("ios-task-empty-write")),
                Some(text) => section.child(self.hint("ios-task-write-content")).child(
                    self.text(text.to_owned())
                        .font_family("Menlo")
                        .text_sm()
                        .line_height(px(20.))
                        .p_3()
                        .rounded(px(10.))
                        .bg(rgb(self.palette.input)),
                ),
                None => section.child(self.hint("ios-task-action-summary")),
            };
            section = section.child(self.button(
                "chat-permission-allow",
                Press::Decide(id.into(), PermissionDecision::AllowOnce),
                true,
            ));
        } else {
            section = section.child(self.hint("ios-task-review-on-mac"));
        }
        section.child(self.button(
            "chat-permission-deny",
            Press::Decide(id.into(), PermissionDecision::Deny),
            false,
        ))
    }
}
