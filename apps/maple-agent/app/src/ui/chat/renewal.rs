use super::{ChatScreen, OpenSettingsSection, Section, theme, tr, widgets};
use gpui::{Context, Div, div, prelude::*, px};

fn due(end: i64, now: i64, dismissed: Option<i64>) -> bool {
    end > now && end.saturating_sub(now) <= 7 * 86_400 && dismissed != Some(end)
}

impl ChatScreen {
    pub(super) fn renewal_notice(&self, now: i64, cx: &mut Context<Self>) -> Option<Div> {
        let end = self.sidebar_plan.as_ref()?.bitcoin_term_end?;
        if self.booting
            || self.update_notice().is_some()
            || !due(end, now, self.dismissed_bitcoin_end)
        {
            return None;
        }
        let date = chrono::DateTime::from_timestamp(end, 0)?.with_timezone(&chrono::Local);
        let label = self.messages.computed(
            "chat-bitcoin-renewal",
            &date.date_naive().to_string(),
            || {
                let date =
                    crate::ui::settings::presentation::date(date.date_naive(), &self.messages);
                self.messages
                    .get("chat-bitcoin-renewal", [("date", date.to_string().into())])
            },
        );
        Some(
            div()
                .mx_2()
                .mb_2()
                .p_2()
                .flex_none()
                .flex()
                .items_center()
                .rounded(theme::RADIUS_MD)
                .border_1()
                .border_color(gpui::rgb(theme::border()))
                .bg(gpui::rgb(theme::bg_elevated()))
                .child(
                    widgets::ghost_button("bitcoin-renewal")
                        .debug_selector(|| "bitcoin-renewal".to_string())
                        .flex_1()
                        .min_w_0()
                        .h_auto()
                        .p_1()
                        .justify_start()
                        .tab_index(6)
                        .on_key_down(Self::sidebar_button_key_down)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .child(gpui::text!(label))
                                .child(
                                    div()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(gpui::rgb(theme::accent_ink()))
                                        .child(gpui::text!(tr("settings-section-billing"))),
                                ),
                        )
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(OpenSettingsSection(Section::Billing))
                        })),
                )
                .child(
                    widgets::icon_button(
                        "dismiss-bitcoin-renewal",
                        "x",
                        tr("native-dismiss"),
                        px(14.),
                        theme::text_muted(),
                    )
                    .debug_selector(|| "dismiss-bitcoin-renewal".to_string())
                    .tab_index(7)
                    .on_key_down(Self::sidebar_button_key_down)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.dismissed_bitcoin_end = Some(end);
                        cx.notify();
                    })),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::due;

    #[test]
    fn final_week_only_and_dismissal_is_term_specific() {
        let end = 1_800_000_000;
        let week = 7 * 86_400;
        assert!(!due(end, end - week - 1, None));
        assert!(due(end, end - week, None));
        assert!(due(end, end - 1, Some(end - 1)));
        assert!(!due(end, end - 1, Some(end)));
        assert!(!due(end, end, None));
        assert!(!due(end, end + 1, None));
    }
}
