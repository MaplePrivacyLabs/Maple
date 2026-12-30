use super::{ChatScreen, theme, tr, widgets};
use crate::settings;
use crate::ui::motion;
use gpui::{Context, Div, div, prelude::*, px};
use sha2::{Digest, Sha256};

#[derive(Default)]
pub(super) struct Reminder {
    session: String,
    sends: u8,
    status: Status,
}

#[derive(Default, PartialEq)]
enum Status {
    #[default]
    Counting,
    Hidden,
    Ready,
    Visible,
}

impl Reminder {
    pub(super) fn hide_if_visible(&mut self) {
        if self.status == Status::Visible {
            self.status = Status::Hidden;
        }
    }

    // Transcript hydration, rejected messages and queue edits don't count.
    fn accepted(&mut self, session: &str) -> bool {
        if self.status != Status::Counting {
            return false;
        }
        if self.session != session {
            self.session = session.to_owned();
            self.sends = 0;
        }
        self.sends += 1;
        if self.sends < 3 {
            return false;
        }
        // Stay hidden during the flag lookup and on failure.
        self.status = Status::Hidden;
        true
    }
}

fn account_key(user: &str) -> String {
    format!("{:x}", Sha256::digest(user.as_bytes()))
}

fn referral_icon(phase: f32) -> Div {
    // Sweep for one second, then rest for four. Phase zero is also the reduced-motion frame.
    let progress = phase * 5.;
    div()
        .relative()
        .flex_none()
        .size(px(32.))
        .mt(px(3.))
        .rounded(theme::RADIUS_MD)
        .overflow_hidden()
        .bg(gpui::rgb(0xff9771))
        .flex()
        .items_center()
        .justify_center()
        .when(progress > 0. && progress < 1., |badge| {
            badge.child(
                div()
                    .absolute()
                    .top_0()
                    .h_full()
                    .w(px(10.))
                    .bg(gpui::rgba(0xffffff55))
                    .left(px(42. * progress - 10.)),
            )
        })
        .child(crate::ui::icons::icon("users", px(18.), 0x321a12))
}

impl ChatScreen {
    pub(super) fn record_referral_send(&mut self, session: &str, cx: &mut Context<Self>) {
        if !self.referral.accepted(session)
            || settings::load_settings()
                .referral_notice_seen
                .contains(&account_key(&self.user_id))
        {
            return;
        }
        let backend = self.backend.clone();
        let user = self.user_id.clone();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<bool>("referrals_enabled", (&user,))
                    .await
            },
            cx,
            |this, result, cx| {
                if let Ok(true) = result {
                    this.referral.status = Status::Ready;
                    cx.notify();
                }
            },
        );
    }

    pub(super) fn referral_notice(
        &mut self,
        expansion: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !matches!(self.referral.status, Status::Ready | Status::Visible)
            || self.booting
            || self.update_notice().is_some()
            || !self.is_selected(&self.referral.session)
        {
            return None;
        }
        if self.referral.status == Status::Ready {
            if expansion < 1. || !self.window_active {
                return None;
            }
            let key = account_key(&self.user_id);
            if settings::load_settings()
                .referral_notice_seen
                .contains(&key)
            {
                self.referral.status = Status::Hidden;
                return None;
            }
            settings::update_settings_in_background(move |settings| {
                settings.referral_notice_seen.insert(key);
            });
            self.referral.status = Status::Visible;
        }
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
                    widgets::ghost_button("refer-friend")
                        .flex_1()
                        .min_w_0()
                        .h_auto()
                        .p_1()
                        .gap_2()
                        .justify_start()
                        .items_start()
                        .tab_index(6)
                        .on_key_down(Self::sidebar_button_key_down)
                        .child(motion::ticker(
                            "referral-shine",
                            motion::REFERRAL_SHINE,
                            |phase| referral_icon(phase).into_any_element(),
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(gpui::rgb(theme::text_primary()))
                                        .child(gpui::text!(tr("chat-referral-title")))
                                        .child(widgets::external_mark(theme::text_muted())),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .child(gpui::text!(tr("chat-referral-reward"))),
                                ),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.referral.hide_if_visible();
                            if let Err(error) = crate::backend::open_invite_page_presented() {
                                this.notice = Some(crate::ui::host_errors::failure_text(&error));
                            }
                            cx.notify();
                        })),
                )
                .child(
                    widgets::icon_button(
                        "dismiss-referral",
                        "x",
                        tr("native-dismiss"),
                        px(14.),
                        theme::text_muted(),
                    )
                    .tab_index(7)
                    .on_key_down(Self::sidebar_button_key_down)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.referral.hide_if_visible();
                        cx.notify();
                    })),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_third_send_in_one_task_requests_the_flag() {
        let mut reminder = Reminder::default();
        assert!(!reminder.accepted("a"));
        assert!(!reminder.accepted("a"));
        assert!(!reminder.accepted("b"));
        assert!(!reminder.accepted("b"));
        assert!(reminder.accepted("b"));
        assert!(!reminder.accepted("b"));
        assert!(!reminder.accepted("c"));
    }

    #[test]
    fn leaving_the_sidebar_only_retires_a_visible_card() {
        let mut reminder = Reminder {
            status: Status::Ready,
            ..Default::default()
        };
        reminder.hide_if_visible();
        assert!(reminder.status == Status::Ready);
        reminder.status = Status::Visible;
        reminder.hide_if_visible();
        assert!(reminder.status == Status::Hidden);
        assert!(!reminder.accepted("other"));
    }

    #[test]
    fn seen_marker_survives_restart_for_just_that_account() {
        let mut settings = settings::AppSettings::default();
        settings.referral_notice_seen.insert(account_key("first"));
        let saved = serde_json::to_string(&settings).unwrap();
        let loaded: settings::AppSettings = serde_json::from_str(&saved).unwrap();
        assert!(loaded.referral_notice_seen.contains(&account_key("first")));
        assert!(!loaded.referral_notice_seen.contains(&account_key("second")));
    }
}
