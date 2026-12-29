use super::{ChatScreen, HolidayResponse, OpenSettingsSection, Section, icon, theme, tr, widgets};
use chrono::NaiveDate;
use gpui::{Context, Div, div, prelude::*, px};

impl ChatScreen {
    fn dismiss_usage_notice(&mut self, cx: &mut Context<Self>) {
        self.dismissed_usage_reset = self.sidebar_plan.as_ref().map(|plan| plan.reset_at.clone());
        cx.notify();
    }

    pub(super) fn sidebar_notice(&self, today: NaiveDate, cx: &mut Context<Self>) -> Option<Div> {
        if self.booting || self.update_notice().is_some() {
            return None;
        }
        // Leave exhausted plans to the existing limit and extra-credit UI.
        let reminder = self.sidebar_plan.as_ref().filter(|plan| {
            (80..100).contains(&plan.percent_used)
                && self.dismissed_usage_reset.as_ref() != Some(&plan.reset_at)
        });
        let usage = reminder.is_some();
        let (action_id, dismiss_id, image, message, action) = if let Some(plan) = reminder {
            (
                "usage-open-billing",
                "dismiss-usage",
                icon("gauge", px(20.), theme::text_secondary()).into_any_element(),
                self.messages.get(
                    "chat-usage-reminder",
                    [("percent", plan.percent_used.into())],
                ),
                tr("chat-usage-options"),
            )
        } else if self.invitation.visible(today) {
            (
                "try-christmas",
                "dismiss-christmas",
                gpui::img(if theme::is_light() {
                    "materials/christmas-light-tree.png"
                } else {
                    "materials/christmas-tree.png"
                })
                .size(px(38.))
                .into_any_element(),
                tr("christmas-invite"),
                tr("christmas-try"),
            )
        } else {
            return None;
        };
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
                    widgets::ghost_button(action_id)
                        .debug_selector(move || action_id.to_string())
                        .flex_1()
                        .min_w_0()
                        .h_auto()
                        .rounded(theme::RADIUS_MD)
                        .p_1()
                        .gap_2()
                        .justify_start()
                        .tab_index(6)
                        .on_key_down(Self::sidebar_button_key_down)
                        .child(image)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .child(gpui::text!(message))
                                .child(
                                    div()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(gpui::rgb(theme::accent_ink()))
                                        .child(gpui::text!(action)),
                                ),
                        )
                        .on_click(cx.listener(move |chat, _, _, cx| {
                            if usage {
                                chat.dismiss_usage_notice(cx);
                                cx.emit(OpenSettingsSection(Section::Billing));
                            } else {
                                cx.emit(HolidayResponse::Try(theme::active().appearance));
                            }
                        })),
                )
                .child(
                    widgets::icon_button(
                        dismiss_id,
                        "x",
                        tr("native-dismiss"),
                        px(14.),
                        theme::text_muted(),
                    )
                    .debug_selector(move || dismiss_id.to_string())
                    .tab_index(7)
                    .on_key_down(Self::sidebar_button_key_down)
                    .on_click(cx.listener(move |chat, _, _, cx| {
                        if usage {
                            chat.dismiss_usage_notice(cx);
                        } else {
                            cx.emit(HolidayResponse::Dismiss);
                        }
                    })),
                ),
        )
    }
}
