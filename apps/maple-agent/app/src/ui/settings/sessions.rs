//! Sessions & Devices section inside Account → Security settings.
//!
//! Displays durable controller (`user`) and remote computer
//! (`managed_work_host`) sessions returned by `GET /v1/sessions`, allows
//! revoking individual non-current sessions or signing out all other devices,
//! and keeps all sorting/grouping/formatting out of `render_*`.

use gpui::{Context, Div, SharedString, div, prelude::*, px, text};

use super::{SettingsScreen, SignOutRequested, subsection_title};
use crate::backend::{MapleAccountSession, MapleRevokedOtherSessions, MapleRevokedSession};
use crate::ui::i18n::{MessageCache, UiText, tr, tr_args};
use crate::ui::task::Failure;
use crate::ui::theme;
use crate::ui::widgets;

const CATEGORY_MANAGED_WORK_HOST: &str = "managed_work_host";

/// Precomputed display fields for one session row so `render_*` never sorts,
/// parses timestamps, or formats Fluent templates per frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SessionDisplayRow {
    pub(super) session_id: String,
    pub(super) is_current: bool,
    pub(super) is_managed_host: bool,
    pub(super) client_label: SharedString,
    pub(super) device_name: Option<SharedString>,
    pub(super) category_label: SharedString,
    pub(super) signed_in_label: SharedString,
    pub(super) last_active_label: SharedString,
    pub(super) secondary_time_label: SharedString,
    pub(super) reason_label: Option<SharedString>,
}

pub(super) struct SessionsState {
    pub(super) raw: Option<Vec<MapleAccountSession>>,
    pub(super) active: Vec<SessionDisplayRow>,
    pub(super) ended: Vec<SessionDisplayRow>,
    pub(super) has_other_active_user_sessions: bool,
    pub(super) has_active_managed_hosts: bool,
    pub(super) include_managed_hosts: bool,
    pub(super) show_ended: bool,
    pub(super) loading: bool,
    pub(super) load_error: Option<UiText>,
    pub(super) auth_rejected: bool,
    pub(super) revoking_id: Option<String>,
    pub(super) revoking_others: bool,
    pub(super) notice: Option<(bool, UiText)>,
    pub(super) ended_toggle_label: SharedString,
}

impl SessionsState {
    pub(super) fn new() -> Self {
        Self {
            raw: None,
            active: Vec::new(),
            ended: Vec::new(),
            has_other_active_user_sessions: false,
            has_active_managed_hosts: false,
            include_managed_hosts: false,
            show_ended: false,
            loading: false,
            load_error: None,
            auth_rejected: false,
            revoking_id: None,
            revoking_others: false,
            notice: None,
            ended_toggle_label: SharedString::default(),
        }
    }

    /// Whether clicking "Sign out other devices" would revoke at least one
    /// active session under the current `include_managed_hosts` selection.
    pub(super) fn can_revoke_others(&self) -> bool {
        self.has_other_active_user_sessions
            || (self.has_active_managed_hosts && self.include_managed_hosts)
    }

    pub(super) fn set_sessions(
        &mut self,
        sessions: Vec<MapleAccountSession>,
        messages: &MessageCache,
    ) {
        self.raw = Some(sessions);
        self.load_error = None;
        self.auth_rejected = false;
        self.rebuild_rows_at(chrono::Utc::now().timestamp(), messages);
        if !self.has_active_managed_hosts {
            self.include_managed_hosts = false;
        }
    }

    pub(super) fn rebuild_rows(&mut self, messages: &MessageCache) {
        self.rebuild_rows_at(chrono::Utc::now().timestamp(), messages);
    }

    pub(super) fn rebuild_rows_at(&mut self, now: i64, messages: &MessageCache) {
        let Some(sessions) = self.raw.as_ref() else {
            self.active.clear();
            self.ended.clear();
            self.has_other_active_user_sessions = false;
            self.has_active_managed_hosts = false;
            self.ended_toggle_label = SharedString::default();
            return;
        };

        let mut active_raw: Vec<&MapleAccountSession> = Vec::new();
        let mut ended_raw: Vec<&MapleAccountSession> = Vec::new();
        for session in sessions {
            if is_session_active(session, now) {
                active_raw.push(session);
            } else {
                ended_raw.push(session);
            }
        }

        active_raw.sort_by(|a, b| {
            b.is_current
                .cmp(&a.is_current)
                .then_with(|| b.last_refreshed_at.cmp(&a.last_refreshed_at))
                .then_with(|| b.approved_at.cmp(&a.approved_at))
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        ended_raw.sort_by(|a, b| {
            ended_timestamp(b)
                .cmp(&ended_timestamp(a))
                .then_with(|| b.last_refreshed_at.cmp(&a.last_refreshed_at))
                .then_with(|| a.session_id.cmp(&b.session_id))
        });

        self.has_other_active_user_sessions = active_raw
            .iter()
            .any(|s| s.category != CATEGORY_MANAGED_WORK_HOST && !s.is_current);
        self.has_active_managed_hosts = active_raw
            .iter()
            .any(|s| s.category == CATEGORY_MANAGED_WORK_HOST);

        self.active = active_raw
            .into_iter()
            .map(|session| build_display_row(session, true, messages))
            .collect();
        self.ended = ended_raw
            .into_iter()
            .map(|session| build_display_row(session, false, messages))
            .collect();
        self.ended_toggle_label = tr_args(
            "settings-sessions-ended-toggle",
            [("count", (self.ended.len() as u64).into())],
        );
    }
}

pub(super) fn effective_expiry(session: &MapleAccountSession) -> i64 {
    match session.absolute_expires_at {
        Some(absolute) => session.inactivity_expires_at.min(absolute),
        None => session.inactivity_expires_at,
    }
}

pub(super) fn is_session_active(session: &MapleAccountSession, now: i64) -> bool {
    session.revoked_at.is_none() && now < effective_expiry(session)
}

fn ended_timestamp(session: &MapleAccountSession) -> i64 {
    session
        .revoked_at
        .unwrap_or_else(|| effective_expiry(session))
}

pub(super) fn client_app_label(client_app: Option<&str>) -> SharedString {
    match client_app {
        Some("chat") => tr("settings-sessions-client-chat"),
        Some("work") => tr("settings-sessions-client-work"),
        Some("proxy") => tr("settings-sessions-client-proxy"),
        Some(CATEGORY_MANAGED_WORK_HOST) => tr("settings-sessions-client-managed-host"),
        _ => tr("settings-sessions-client-unknown"),
    }
}

pub(super) fn category_label(category: &str) -> SharedString {
    if category == CATEGORY_MANAGED_WORK_HOST {
        tr("settings-sessions-category-managed-host")
    } else {
        tr("settings-sessions-category-device")
    }
}

pub(super) fn revocation_reason_label(
    revoked_at: Option<i64>,
    reason: Option<&str>,
) -> SharedString {
    if revoked_at.is_none() {
        return tr("settings-sessions-reason-expired");
    }
    match reason {
        Some("logout") => tr("settings-sessions-reason-logout"),
        Some("user_revoked_session" | "user_revoked_host") => {
            tr("settings-sessions-reason-revoked")
        }
        Some("password_changed") => tr("settings-sessions-reason-password-changed"),
        Some("refresh_reuse_detected") => tr("settings-sessions-reason-security-revoked"),
        Some("account_deleted") => tr("settings-sessions-reason-account-deleted"),
        _ => tr("settings-sessions-reason-revoked"),
    }
}

fn format_unix_date(timestamp: i64, messages: &MessageCache) -> SharedString {
    let key = timestamp.to_string();
    messages.computed(
        "settings-sessions-date",
        &key,
        || match chrono::DateTime::from_timestamp(timestamp, 0) {
            Some(dt) => {
                super::presentation::date(dt.with_timezone(&chrono::Local).date_naive(), messages)
            }
            None => key.clone().into(),
        },
    )
}

fn build_display_row(
    session: &MapleAccountSession,
    active: bool,
    messages: &MessageCache,
) -> SessionDisplayRow {
    let signed_in_date = format_unix_date(session.approved_at, messages);
    let last_active_date = format_unix_date(session.last_refreshed_at, messages);
    let secondary_time_label = if active {
        let expires_date = format_unix_date(effective_expiry(session), messages);
        tr_args(
            "settings-sessions-expires-on",
            [("date", expires_date.to_string().into())],
        )
    } else {
        let ended_date = format_unix_date(ended_timestamp(session), messages);
        tr_args(
            "settings-sessions-ended-on",
            [("date", ended_date.to_string().into())],
        )
    };
    let device_name = session
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| SharedString::from(name.to_owned()));

    SessionDisplayRow {
        session_id: session.session_id.clone(),
        is_current: session.is_current,
        is_managed_host: session.category == CATEGORY_MANAGED_WORK_HOST,
        client_label: client_app_label(session.client_app.as_deref()),
        device_name,
        category_label: category_label(&session.category),
        signed_in_label: tr_args(
            "settings-sessions-signed-in-on",
            [("date", signed_in_date.to_string().into())],
        ),
        last_active_label: tr_args(
            "settings-sessions-last-active-on",
            [("date", last_active_date.to_string().into())],
        ),
        secondary_time_label,
        reason_label: (!active).then(|| {
            revocation_reason_label(session.revoked_at, session.revocation_reason.as_deref())
        }),
    }
}

pub(super) fn is_auth_rejected_failure(failure: &Failure) -> bool {
    match failure {
        Failure::Host(host) => host.code == "account-auth-rejected",
        Failure::Context { inner, .. } => is_auth_rejected_failure(inner),
        _ => false,
    }
}

impl SettingsScreen {
    pub(super) fn load_account_sessions(&mut self, cx: &mut Context<Self>) {
        if self.sessions.loading {
            return;
        }
        self.sessions.loading = true;
        self.sessions.load_error = None;
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call_presented(
            async move {
                backend
                    .call_presented::<Vec<MapleAccountSession>>(
                        "list_account_sessions",
                        (&user_id,),
                    )
                    .await
            },
            cx,
            |this, result, cx| {
                this.sessions.loading = false;
                match result {
                    Ok(sessions) => {
                        this.sessions.set_sessions(sessions, &this.messages);
                    }
                    Err(failure) => {
                        this.sessions.auth_rejected = is_auth_rejected_failure(&failure);
                        this.sessions.load_error = Some(failure.into());
                    }
                }
                if this.settings.application_vim_enabled {
                    this.reconcile_application_vim_target();
                }
                cx.notify();
            },
        );
    }

    pub(super) fn revoke_account_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        if self.sessions.revoking_id.is_some() || self.sessions.revoking_others {
            return;
        }
        self.sessions.revoking_id = Some(session_id.clone());
        self.sessions.notice = None;
        cx.notify();
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call_presented(
            async move {
                backend
                    .call_presented::<MapleRevokedSession>(
                        "revoke_account_session",
                        (&user_id, &session_id),
                    )
                    .await
            },
            cx,
            |this, result, cx| {
                this.sessions.revoking_id = None;
                match result {
                    Ok(_) => {
                        this.sessions.notice =
                            Some((true, UiText::key("settings-sessions-revoked-one")));
                        this.load_account_sessions(cx);
                    }
                    Err(failure) => {
                        this.sessions.auth_rejected = is_auth_rejected_failure(&failure);
                        this.sessions.notice = Some((false, failure.into()));
                    }
                }
                cx.notify();
            },
        );
    }

    pub(super) fn revoke_other_account_sessions(&mut self, cx: &mut Context<Self>) {
        if self.sessions.revoking_others || self.sessions.revoking_id.is_some() {
            return;
        }
        if !self.sessions.can_revoke_others() {
            return;
        }
        let include_managed_hosts = self.sessions.include_managed_hosts;
        self.sessions.revoking_others = true;
        self.sessions.notice = None;
        cx.notify();
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call_presented(
            async move {
                backend
                    .call_presented::<MapleRevokedOtherSessions>(
                        "revoke_other_account_sessions",
                        (&user_id, include_managed_hosts),
                    )
                    .await
            },
            cx,
            |this, result, cx| {
                this.sessions.revoking_others = false;
                match result {
                    Ok(summary) => {
                        this.sessions.include_managed_hosts = false;
                        let notice = if summary.revoked_count == 0 {
                            UiText::key("settings-sessions-revoked-none")
                        } else {
                            UiText::message(
                                "settings-sessions-revoked-others",
                                [("count", summary.revoked_count.into())],
                            )
                        };
                        this.sessions.notice = Some((true, notice));
                        this.load_account_sessions(cx);
                    }
                    Err(failure) => {
                        this.sessions.auth_rejected = is_auth_rejected_failure(&failure);
                        this.sessions.notice = Some((false, failure.into()));
                    }
                }
                cx.notify();
            },
        );
    }

    pub(super) fn toggle_sessions_include_managed_hosts(&mut self, cx: &mut Context<Self>) {
        self.sessions.include_managed_hosts = !self.sessions.include_managed_hosts;
        cx.notify();
    }

    pub(super) fn toggle_sessions_ended(&mut self, cx: &mut Context<Self>) {
        self.sessions.show_ended = !self.sessions.show_ended;
        cx.notify();
    }

    pub(super) fn render_sessions_section(&self, cx: &mut Context<Self>) -> Div {
        let mut section = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(subsection_title(&tr("settings-sessions-title")))
                    .child(
                        widgets::ghost_button("account-sessions-refresh")
                            .debug_selector(|| "account-sessions-refresh".into())
                            .py_1()
                            .px_2()
                            .when(!self.sessions.loading, |btn| {
                                btn.on_click(cx.listener(|this, _event, _window, cx| {
                                    this.load_account_sessions(cx);
                                    cx.notify();
                                }))
                            })
                            .child(text!(if self.sessions.loading {
                                tr("settings-sessions-refreshing")
                            } else {
                                tr("settings-sessions-refresh")
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(gpui::rgb(theme::text_muted()))
                    .child(text!(tr("settings-sessions-prerollout-note"))),
            );

        if self.sessions.auth_rejected {
            section = section.child(
                widgets::card_row()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(gpui::rgb(theme::status_error()))
                            .child(text!(tr("settings-sessions-auth-expired"))),
                    )
                    .child(
                        widgets::secondary_button("account-sessions-sign-in-again")
                            .debug_selector(|| "account-sessions-sign-in-again".into())
                            .flex_none()
                            .py_1p5()
                            .on_click(cx.listener(|_this, _event, _window, cx| {
                                cx.emit(SignOutRequested);
                            }))
                            .child(text!(tr("settings-account-sign-out"))),
                    ),
            );
        } else if let Some(error) = &self.sessions.load_error {
            section = section.child(widgets::banner(widgets::Tone::Error, error.clone()));
        }

        if let Some((ok, notice)) = &self.sessions.notice {
            let tone = if *ok {
                widgets::Tone::Info
            } else {
                widgets::Tone::Error
            };
            section = section.child(widgets::banner(tone, notice.clone()));
        }

        if self.sessions.raw.is_none() && self.sessions.loading {
            return section.child(
                div()
                    .text_sm()
                    .text_color(gpui::rgb(theme::text_faint()))
                    .child(text!(tr("settings-sessions-loading"))),
            );
        }

        if !self.sessions.active.is_empty() {
            let rows = self
                .sessions
                .active
                .iter()
                .map(|row| self.render_active_session_row(row, cx));
            section = section.child(widgets::card_stack(rows));
        } else if self.sessions.raw.is_some() {
            section = section.child(
                widgets::card_row().child(
                    div()
                        .text_sm()
                        .text_color(gpui::rgb(theme::text_muted()))
                        .child(text!(tr("settings-sessions-empty"))),
                ),
            );
        }

        if self.sessions.has_other_active_user_sessions || self.sessions.has_active_managed_hosts {
            section = section.child(self.render_revoke_others_card(cx));
        }

        if !self.sessions.ended.is_empty() {
            section = section.child(self.render_ended_sessions_block(cx));
        }

        section
    }

    fn render_active_session_row(
        &self,
        row: &SessionDisplayRow,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let is_revoking = self.sessions.revoking_id.as_deref() == Some(row.session_id.as_str());
        let action_disabled = self.sessions.revoking_id.is_some() || self.sessions.revoking_others;

        let mut title_row = div().flex().items_center().flex_wrap().gap_2().child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(gpui::rgb(theme::text_primary()))
                .child(text!(
                    id = format!("session-client-{}", row.session_id),
                    row.client_label.clone()
                )),
        );
        if let Some(device_name) = &row.device_name {
            title_row = title_row.child(
                div()
                    .text_sm()
                    .text_color(gpui::rgb(theme::text_secondary()))
                    .child(text!(
                        id = format!("session-device-{}", row.session_id),
                        device_name.clone()
                    )),
            );
        }
        title_row = title_row.child(widgets::status_badge(
            row.category_label.clone(),
            if row.is_managed_host {
                theme::accent()
            } else {
                theme::text_muted()
            },
        ));
        if row.is_current {
            title_row = title_row.child(widgets::status_badge(
                tr("settings-sessions-current-badge"),
                theme::status_success(),
            ));
        }

        let dates_row = div()
            .flex()
            .flex_wrap()
            .gap_x_3()
            .gap_y_1()
            .text_xs()
            .text_color(gpui::rgb(theme::text_muted()))
            .child(text!(
                id = format!("session-signed-in-{}", row.session_id),
                row.signed_in_label.clone()
            ))
            .child(text!(
                id = format!("session-last-active-{}", row.session_id),
                row.last_active_label.clone()
            ))
            .child(text!(
                id = format!("session-expires-{}", row.session_id),
                row.secondary_time_label.clone()
            ));

        let mut card = widgets::card_row()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(title_row)
                    .child(dates_row),
            );

        if !row.is_current {
            let sid = row.session_id.clone();
            let button_id =
                SharedString::from(format!("account-session-revoke-{}", row.session_id));
            let debug_id = button_id.clone();
            let mut btn = widgets::danger_outline_button(button_id)
                .debug_selector(move || debug_id.to_string())
                .flex_none()
                .py_1()
                .px_2p5()
                .child(text!(
                    id = format!("session-revoke-label-{}", row.session_id),
                    if is_revoking {
                        tr("settings-sessions-revoking")
                    } else {
                        tr("settings-sessions-revoke")
                    }
                ));
            if action_disabled {
                btn = btn.opacity(0.5);
            } else {
                btn = btn.on_click(cx.listener(move |this, _event, _window, cx| {
                    this.revoke_account_session(sid.clone(), cx);
                }));
            }
            card = card.child(btn);
        }

        card.into_any_element()
    }

    fn render_revoke_others_card(&self, cx: &mut Context<Self>) -> Div {
        let can_submit = self.sessions.can_revoke_others()
            && !self.sessions.revoking_others
            && self.sessions.revoking_id.is_none();

        let mut left =
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .child(super::setting_copy(
                    tr("settings-sessions-revoke-others-title"),
                    tr("settings-sessions-revoke-others-subtitle"),
                ));

        if self.sessions.has_active_managed_hosts {
            left = left.child(
                widgets::checkbox(
                    "account-sessions-include-managed-hosts",
                    self.sessions.include_managed_hosts,
                    tr("settings-sessions-include-managed-hosts"),
                )
                .debug_selector(|| "account-sessions-include-managed-hosts".into())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.toggle_sessions_include_managed_hosts(cx);
                })),
            );
        }

        let mut button = widgets::secondary_button("account-sessions-revoke-others")
            .debug_selector(|| "account-sessions-revoke-others".into())
            .flex_none()
            .py_1p5()
            .child(text!(if self.sessions.revoking_others {
                tr("settings-sessions-revoking-others")
            } else {
                tr("settings-sessions-revoke-others")
            }));
        if can_submit {
            button = button.on_click(cx.listener(|this, _event, _window, cx| {
                this.revoke_other_account_sessions(cx);
            }));
        } else {
            button = button.opacity(0.5);
        }

        widgets::card_row()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(left)
            .child(button)
    }

    fn render_ended_sessions_block(&self, cx: &mut Context<Self>) -> Div {
        let mut block = div().flex().flex_col().gap_2().child(
            widgets::ghost_button("account-sessions-ended-toggle")
                .debug_selector(|| "account-sessions-ended-toggle".into())
                .self_start()
                .py_1()
                .px_2()
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.toggle_sessions_ended(cx);
                }))
                .child(text!(self.sessions.ended_toggle_label.clone())),
        );

        if self.sessions.show_ended {
            let rows = self
                .sessions
                .ended
                .iter()
                .map(|row| self.render_ended_session_row(row));
            block = block.child(widgets::card_stack(rows));
        }

        block
    }

    fn render_ended_session_row(&self, row: &SessionDisplayRow) -> gpui::AnyElement {
        let mut title_row = div().flex().items_center().flex_wrap().gap_2().child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(gpui::rgb(theme::text_secondary()))
                .child(text!(
                    id = format!("session-ended-client-{}", row.session_id),
                    row.client_label.clone()
                )),
        );
        if let Some(device_name) = &row.device_name {
            title_row = title_row.child(
                div()
                    .text_sm()
                    .text_color(gpui::rgb(theme::text_muted()))
                    .child(text!(
                        id = format!("session-ended-device-{}", row.session_id),
                        device_name.clone()
                    )),
            );
        }
        title_row = title_row.child(widgets::status_badge(
            row.category_label.clone(),
            theme::text_muted(),
        ));
        if let Some(reason) = &row.reason_label {
            title_row = title_row.child(widgets::status_badge(reason.clone(), theme::text_faint()));
        }

        let dates_row = div()
            .flex()
            .flex_wrap()
            .gap_x_3()
            .gap_y_1()
            .text_xs()
            .text_color(gpui::rgb(theme::text_faint()))
            .child(text!(
                id = format!("session-ended-signed-in-{}", row.session_id),
                row.signed_in_label.clone()
            ))
            .child(text!(
                id = format!("session-ended-at-{}", row.session_id),
                row.secondary_time_label.clone()
            ));

        widgets::card_row()
            .flex()
            .flex_col()
            .gap_1()
            .py(px(10.))
            .child(title_row)
            .child(dates_row)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::HostFailure;
    use crate::ui::i18n::TestLocalizationGuard;

    #[allow(clippy::too_many_arguments)]
    fn sample_session(
        id: &str,
        category: &str,
        is_current: bool,
        client_app: Option<&str>,
        last_refreshed_at: i64,
        inactivity_expires_at: i64,
        revoked_at: Option<i64>,
        revocation_reason: Option<&str>,
    ) -> MapleAccountSession {
        MapleAccountSession {
            session_id: id.into(),
            category: category.into(),
            is_current,
            client_app: client_app.map(str::to_owned),
            device_name: (category == CATEGORY_MANAGED_WORK_HOST)
                .then(|| "Work Sandbox".to_owned()),
            host_public_key: (category == CATEGORY_MANAGED_WORK_HOST).then(|| "a".repeat(64)),
            approved_at: last_refreshed_at - 100,
            last_refreshed_at,
            inactivity_expires_at,
            absolute_expires_at: (category == CATEGORY_MANAGED_WORK_HOST)
                .then_some(inactivity_expires_at + 1000),
            revoked_at,
            revocation_reason: revocation_reason.map(str::to_owned),
        }
    }

    #[test]
    fn client_app_and_category_labels_match_contract() {
        let _guard = TestLocalizationGuard::enable();
        assert_eq!(client_app_label(Some("chat")).as_ref(), "Maple Research");
        assert_eq!(client_app_label(Some("work")).as_ref(), "Maple Work");
        assert_eq!(client_app_label(Some("proxy")).as_ref(), "Maple Proxy");
        assert_eq!(
            client_app_label(Some("managed_work_host")).as_ref(),
            "Remote computer"
        );
        assert_eq!(client_app_label(None).as_ref(), "Maple session");
        assert_eq!(client_app_label(Some("unknown")).as_ref(), "Maple session");

        assert_eq!(category_label("user").as_ref(), "Device");
        assert_eq!(
            category_label("managed_work_host").as_ref(),
            "Remote computer"
        );
    }

    #[test]
    fn revocation_reason_labels_cover_all_server_reasons_and_expired() {
        let _guard = TestLocalizationGuard::enable();
        assert_eq!(
            revocation_reason_label(Some(10), Some("logout")).as_ref(),
            "Signed out"
        );
        assert_eq!(
            revocation_reason_label(Some(10), Some("user_revoked_session")).as_ref(),
            "Revoked"
        );
        assert_eq!(
            revocation_reason_label(Some(10), Some("user_revoked_host")).as_ref(),
            "Revoked"
        );
        assert_eq!(
            revocation_reason_label(Some(10), Some("password_changed")).as_ref(),
            "Password changed"
        );
        assert_eq!(
            revocation_reason_label(Some(10), Some("refresh_reuse_detected")).as_ref(),
            "Security revoked"
        );
        assert_eq!(
            revocation_reason_label(Some(10), Some("account_deleted")).as_ref(),
            "Account deleted"
        );
        assert_eq!(revocation_reason_label(None, None).as_ref(), "Expired");
    }

    #[test]
    fn rebuild_rows_groups_active_vs_ended_sorts_and_defaults_include_managed_hosts_false() {
        let _guard = TestLocalizationGuard::enable();
        let now = 1_750_000_000;
        let messages = MessageCache::default();
        let mut state = SessionsState::new();
        assert!(!state.include_managed_hosts);
        assert!(!state.show_ended);

        state.raw = Some(vec![
            sample_session(
                "other-user",
                "user",
                false,
                Some("chat"),
                now - 10,
                now + 3600,
                None,
                None,
            ),
            sample_session(
                "current-work",
                "user",
                true,
                Some("work"),
                now - 50,
                now + 3600,
                None,
                None,
            ),
            sample_session(
                "host-active",
                CATEGORY_MANAGED_WORK_HOST,
                false,
                Some(CATEGORY_MANAGED_WORK_HOST),
                now - 20,
                now + 3600,
                None,
                None,
            ),
            sample_session(
                "revoked-chat",
                "user",
                false,
                Some("chat"),
                now - 500,
                now + 3600,
                Some(now - 30),
                Some("logout"),
            ),
            sample_session(
                "expired-user",
                "user",
                false,
                None,
                now - 900,
                now - 1,
                None,
                None,
            ),
        ]);
        state.rebuild_rows_at(now, &messages);

        assert_eq!(state.active.len(), 3);
        assert_eq!(state.active[0].session_id, "current-work");
        assert!(state.active[0].is_current);
        assert_eq!(state.active[1].session_id, "other-user");
        assert_eq!(state.active[2].session_id, "host-active");
        assert!(state.active[2].is_managed_host);

        assert_eq!(state.ended.len(), 2);
        assert_eq!(state.ended[0].session_id, "expired-user");
        assert_eq!(state.ended[0].reason_label.as_deref(), Some("Expired"));
        assert_eq!(state.ended[1].session_id, "revoked-chat");
        assert_eq!(state.ended[1].reason_label.as_deref(), Some("Signed out"));

        assert!(state.has_other_active_user_sessions);
        assert!(state.has_active_managed_hosts);
        assert!(!state.include_managed_hosts);
        assert!(state.can_revoke_others());
    }

    #[test]
    fn include_managed_hosts_gates_revoke_others_when_only_managed_hosts_exist() {
        let _guard = TestLocalizationGuard::enable();
        let now = 1_750_000_000;
        let messages = MessageCache::default();
        let mut state = SessionsState::new();
        state.raw = Some(vec![
            sample_session(
                "current-work",
                "user",
                true,
                Some("work"),
                now - 50,
                now + 3600,
                None,
                None,
            ),
            sample_session(
                "host-active",
                CATEGORY_MANAGED_WORK_HOST,
                false,
                Some(CATEGORY_MANAGED_WORK_HOST),
                now - 20,
                now + 3600,
                None,
                None,
            ),
        ]);
        state.rebuild_rows_at(now, &messages);

        assert!(!state.has_other_active_user_sessions);
        assert!(state.has_active_managed_hosts);
        assert!(!state.include_managed_hosts);
        assert!(!state.can_revoke_others());

        state.include_managed_hosts = true;
        assert!(state.can_revoke_others());
    }

    #[test]
    fn auth_rejection_detection_identifies_account_auth_rejected_code() {
        let rejected = Failure::Host(HostFailure::new("account-auth-rejected", "rejected"));
        assert!(is_auth_rejected_failure(&rejected));
        let wrapped = rejected.with_context("k", Vec::new(), None);
        assert!(is_auth_rejected_failure(&wrapped));

        let other = Failure::Host(HostFailure::new("sessions-load-status", "failed"));
        assert!(!is_auth_rejected_failure(&other));
    }
}
