//! Sessions & Devices section inside Account → Security settings.
//!
//! Displays durable controller (`user`) and cloud sandbox
//! (`managed_work_host`) sessions returned by `GET /v1/sessions`, allows
//! revoking individual non-current sessions or signing out all other devices
//! behind two-step inline confirmation, and keeps all sorting/grouping/
//! formatting out of `render_*`.

use gpui::{Context, Div, SharedString, div, prelude::*, px, text};

use super::{
    SettingsScreen, SettingsTarget, SignOutRequested, account::AccountTarget, subsection_title,
};
use crate::backend::{MapleAccountSession, MapleRevokedOtherSessions, MapleRevokedSession};
use crate::ui::i18n::{MessageCache, UiText, tr, tr_args};
use crate::ui::task::Failure;
use crate::ui::theme;
use crate::ui::widgets;

const CATEGORY_MANAGED_WORK_HOST: &str = "managed_work_host";
const SESSIONS_TAB_INDEX: isize = 15;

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
    pub(super) has_active_managed_hosts: bool,
    pub(super) include_managed_hosts: bool,
    pub(super) show_ended: bool,
    pub(super) loading: bool,
    pub(super) load_generation: u64,
    pub(super) load_error: Option<UiText>,
    pub(super) auth_rejected: bool,
    pub(super) confirm_revoke_id: Option<String>,
    pub(super) confirm_revoke_others: bool,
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
            has_active_managed_hosts: false,
            include_managed_hosts: false,
            show_ended: false,
            loading: false,
            load_generation: 0,
            load_error: None,
            auth_rejected: false,
            confirm_revoke_id: None,
            confirm_revoke_others: false,
            revoking_id: None,
            revoking_others: false,
            notice: None,
            ended_toggle_label: SharedString::default(),
        }
    }

    pub(super) fn clear_confirmations(&mut self) {
        self.confirm_revoke_id = None;
        self.confirm_revoke_others = false;
    }

    /// Whether "Sign out other devices" is available: stays enabled whenever
    /// any active session is loaded so users can also revoke invisible
    /// pre-rollout legacy tokens via `users.legacy_tokens_revoked_before`.
    pub(super) fn can_revoke_others(&self) -> bool {
        !self.active.is_empty()
    }

    /// Whether the server identified a durable session row for this device.
    /// When `false`, the caller is still on a pre-rollout legacy token, so
    /// `POST /v1/sessions/revoke-others` advances
    /// `legacy_tokens_revoked_before` and will sign out this device too.
    pub(super) fn has_current_session(&self) -> bool {
        self.active.iter().any(|row| row.is_current)
    }

    pub(super) fn revoke_others_title(&self) -> SharedString {
        if self.has_current_session() {
            tr("settings-sessions-revoke-others-title")
        } else {
            tr("settings-sessions-revoke-all-legacy-title")
        }
    }

    pub(super) fn revoke_others_subtitle(&self) -> SharedString {
        if self.has_current_session() {
            tr("settings-sessions-revoke-others-subtitle")
        } else {
            tr("settings-sessions-revoke-all-legacy-subtitle")
        }
    }

    pub(super) fn revoke_others_button_label(&self) -> SharedString {
        if self.revoking_others {
            tr("settings-sessions-revoking-others")
        } else if self.confirm_revoke_others {
            if self.has_current_session() {
                tr("settings-sessions-confirm-revoke-others")
            } else {
                tr("settings-sessions-confirm-revoke-all-legacy")
            }
        } else if self.has_current_session() {
            tr("settings-sessions-revoke-others")
        } else {
            tr("settings-sessions-revoke-all-legacy")
        }
    }

    /// Start a new sessions list load and return its monotonic generation.
    /// Supersedes any older in-flight read so a post-revoke reload is never
    /// dropped or overwritten by an earlier refresh response.
    pub(super) fn begin_load(&mut self) -> u64 {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.loading = true;
        self.load_error = None;
        self.clear_confirmations();
        self.load_generation
    }

    /// Apply a sessions list response only if it matches the latest
    /// generation. Returns `false` when the response is stale and was ignored.
    pub(super) fn finish_load(
        &mut self,
        generation: u64,
        result: Result<Vec<MapleAccountSession>, Failure>,
        messages: &MessageCache,
    ) -> bool {
        if generation != self.load_generation {
            return false;
        }
        self.loading = false;
        match result {
            Ok(sessions) => {
                self.set_sessions(sessions, messages);
            }
            Err(failure) => {
                self.auth_rejected = is_auth_rejected_failure(&failure);
                self.load_error = Some(failure.into());
            }
        }
        true
    }

    pub(super) fn set_sessions(
        &mut self,
        sessions: Vec<MapleAccountSession>,
        messages: &MessageCache,
    ) {
        self.raw = Some(sessions);
        self.load_error = None;
        self.auth_rejected = false;
        self.clear_confirmations();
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
    session
        .is_active
        .unwrap_or_else(|| session.revoked_at.is_none() && now < effective_expiry(session))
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
        Some("session_limit_evicted") => tr("settings-sessions-reason-session-limit"),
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

fn session_status_badge(id: String, label: SharedString, color: u32) -> gpui::Stateful<Div> {
    div()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || id.clone())
        .role(gpui::Role::Status)
        .aria_label(label.clone())
        .flex_none()
        .px_2()
        .py_0p5()
        .rounded_full()
        .bg(gpui::rgb(theme::bg_sidebar_pill()))
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(gpui::rgb(color))
        .child(label)
}

impl SettingsScreen {
    /// Interactive controls in the Sessions & Devices section, in display order,
    /// for Application Vim navigation.
    pub(super) fn sessions_targets(&self) -> Vec<SettingsTarget> {
        let mut targets = vec![SettingsTarget::Account(AccountTarget::SessionsRefresh)];
        if self.sessions.auth_rejected || self.account.auth_rejected {
            targets.push(SettingsTarget::Account(AccountTarget::SessionsSignInAgain));
        }
        for row in &self.sessions.active {
            if row.is_current {
                continue;
            }
            if self.sessions.confirm_revoke_id.as_deref() == Some(row.session_id.as_str()) {
                targets.push(SettingsTarget::Account(AccountTarget::SessionCancelRevoke(
                    row.session_id.clone(),
                )));
            }
            targets.push(SettingsTarget::Account(AccountTarget::SessionRevoke(
                row.session_id.clone(),
            )));
        }
        if !self.sessions.active.is_empty() {
            if self.sessions.has_active_managed_hosts {
                targets.push(SettingsTarget::Account(
                    AccountTarget::SessionsIncludeManagedHosts,
                ));
            }
            if self.sessions.confirm_revoke_others {
                targets.push(SettingsTarget::Account(
                    AccountTarget::SessionsCancelRevokeOthers,
                ));
            }
            targets.push(SettingsTarget::Account(AccountTarget::SessionsRevokeOthers));
        }
        if !self.sessions.ended.is_empty() {
            targets.push(SettingsTarget::Account(AccountTarget::SessionsEndedToggle));
        }
        targets
    }

    pub(super) fn load_account_sessions(&mut self, cx: &mut Context<Self>) {
        let generation = self.sessions.begin_load();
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
            move |this, result, cx| {
                if !this
                    .sessions
                    .finish_load(generation, result, &this.messages)
                {
                    return;
                }
                if this.settings.application_vim_enabled {
                    this.reconcile_application_vim_target();
                }
                cx.notify();
            },
        );
    }

    pub(super) fn cancel_revoke_account_session(&mut self, cx: &mut Context<Self>) {
        if self.sessions.confirm_revoke_id.is_none() {
            return;
        }
        self.sessions.confirm_revoke_id = None;
        if self.settings.application_vim_enabled {
            self.reconcile_application_vim_target();
        }
        cx.notify();
    }

    pub(super) fn cancel_revoke_other_account_sessions(&mut self, cx: &mut Context<Self>) {
        if !self.sessions.confirm_revoke_others {
            return;
        }
        self.sessions.confirm_revoke_others = false;
        if self.settings.application_vim_enabled {
            self.reconcile_application_vim_target();
        }
        cx.notify();
    }

    /// First press asks for inline confirmation on the row; the second revokes.
    pub(super) fn revoke_account_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        if self.sessions.revoking_id.is_some() || self.sessions.revoking_others {
            return;
        }
        if self.sessions.confirm_revoke_id.as_deref() != Some(session_id.as_str()) {
            self.sessions.confirm_revoke_id = Some(session_id);
            self.sessions.confirm_revoke_others = false;
            if self.settings.application_vim_enabled {
                self.reconcile_application_vim_target();
            }
            cx.notify();
            return;
        }
        self.sessions.clear_confirmations();
        self.sessions.revoking_id = Some(session_id.clone());
        self.sessions.notice = None;
        if self.settings.application_vim_enabled {
            self.reconcile_application_vim_target();
        }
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
                if this.settings.application_vim_enabled {
                    this.reconcile_application_vim_target();
                }
                cx.notify();
            },
        );
    }

    /// First press asks for inline confirmation; the second revokes all other sessions.
    pub(super) fn revoke_other_account_sessions(&mut self, cx: &mut Context<Self>) {
        if self.sessions.revoking_others || self.sessions.revoking_id.is_some() {
            return;
        }
        if !self.sessions.can_revoke_others() {
            return;
        }
        if !self.sessions.confirm_revoke_others {
            self.sessions.confirm_revoke_id = None;
            self.sessions.confirm_revoke_others = true;
            if self.settings.application_vim_enabled {
                self.reconcile_application_vim_target();
            }
            cx.notify();
            return;
        }
        let include_managed_hosts =
            self.sessions.has_active_managed_hosts && self.sessions.include_managed_hosts;
        self.sessions.clear_confirmations();
        self.sessions.revoking_others = true;
        self.sessions.notice = None;
        if self.settings.application_vim_enabled {
            self.reconcile_application_vim_target();
        }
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
                if this.settings.application_vim_enabled {
                    this.reconcile_application_vim_target();
                }
                cx.notify();
            },
        );
    }

    pub(super) fn toggle_sessions_include_managed_hosts(&mut self, cx: &mut Context<Self>) {
        self.sessions.include_managed_hosts = !self.sessions.include_managed_hosts;
        if !self.sessions.can_revoke_others() {
            self.sessions.confirm_revoke_others = false;
        }
        if self.settings.application_vim_enabled {
            self.reconcile_application_vim_target();
        }
        cx.notify();
    }

    pub(super) fn toggle_sessions_ended(&mut self, cx: &mut Context<Self>) {
        self.sessions.show_ended = !self.sessions.show_ended;
        cx.notify();
    }

    pub(super) fn render_sessions_auth_expired_banner(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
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
                self.application_target(
                    || SettingsTarget::Account(AccountTarget::SessionsSignInAgain),
                    widgets::secondary_button("account-sessions-sign-in-again")
                        .debug_selector(|| "account-sessions-sign-in-again".into())
                        .flex_none()
                        .py_1p5()
                        .tab_index(SESSIONS_TAB_INDEX)
                        .on_click(cx.listener(|_this, _event, _window, cx| {
                            cx.emit(SignOutRequested);
                        }))
                        .on_key_down(Self::on_press_key(
                            |_this, cx| cx.emit(SignOutRequested),
                            cx,
                        ))
                        .child(text!(tr("settings-sessions-sign-in-again"))),
                ),
            )
            .into_any_element()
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
                        self.application_target(
                            || SettingsTarget::Account(AccountTarget::SessionsRefresh),
                            widgets::ghost_button("account-sessions-refresh")
                                .debug_selector(|| "account-sessions-refresh".into())
                                .py_1()
                                .px_2()
                                .tab_index(SESSIONS_TAB_INDEX)
                                .when(!self.sessions.loading, |btn| {
                                    btn.on_click(cx.listener(|this, _event, _window, cx| {
                                        this.load_account_sessions(cx);
                                        cx.notify();
                                    }))
                                    .on_key_down(
                                        Self::on_press_key(
                                            |this, cx| {
                                                this.load_account_sessions(cx);
                                                cx.notify();
                                            },
                                            cx,
                                        ),
                                    )
                                })
                                .child(text!(if self.sessions.loading {
                                    tr("settings-sessions-refreshing")
                                } else {
                                    tr("settings-sessions-refresh")
                                })),
                        ),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(gpui::rgb(theme::text_muted()))
                    .child(text!(tr("settings-sessions-prerollout-note"))),
            );

        if self.sessions.auth_rejected || self.account.auth_rejected {
            section = section.child(self.render_sessions_auth_expired_banner(cx));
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

        if !self.sessions.active.is_empty() {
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
        let is_confirming =
            self.sessions.confirm_revoke_id.as_deref() == Some(row.session_id.as_str());
        let is_revoking = self.sessions.revoking_id.as_deref() == Some(row.session_id.as_str());
        let action_disabled = self.sessions.revoking_id.is_some() || self.sessions.revoking_others;

        let (primary_label, secondary_label) = session_row_labels(row);
        let mut title_row = div().flex().items_center().flex_wrap().gap_2().child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(gpui::rgb(theme::text_primary()))
                .child(text!(
                    id = format!("session-client-{}", row.session_id),
                    primary_label
                )),
        );
        if let Some(subtitle) = secondary_label {
            title_row = title_row.child(
                div()
                    .text_sm()
                    .text_color(gpui::rgb(theme::text_secondary()))
                    .child(text!(
                        id = format!("session-device-{}", row.session_id),
                        subtitle
                    )),
            );
        }
        title_row = title_row.child(session_status_badge(
            format!("session-category-{}", row.session_id),
            row.category_label.clone(),
            if row.is_managed_host {
                theme::accent_ink_strong()
            } else {
                theme::text_muted()
            },
        ));
        if row.is_current {
            title_row = title_row.child(session_status_badge(
                format!("session-current-{}", row.session_id),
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
            let label = text!(
                id = format!("session-revoke-label-{}", row.session_id),
                if is_revoking {
                    tr("settings-sessions-revoking")
                } else if is_confirming {
                    tr("settings-sessions-confirm-revoke")
                } else {
                    tr("settings-sessions-revoke")
                }
            );
            let revoke_target_sid = sid.clone();
            let revoke_btn = if is_confirming || is_revoking {
                let mut btn = widgets::danger_button(button_id)
                    .debug_selector(move || debug_id.to_string())
                    .flex_none()
                    .py_1()
                    .px_2p5()
                    .tab_index(SESSIONS_TAB_INDEX)
                    .child(label);
                if action_disabled {
                    btn = btn.opacity(0.5);
                } else {
                    let click_sid = sid.clone();
                    let key_sid = sid.clone();
                    btn = btn
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.revoke_account_session(click_sid.clone(), cx);
                        }))
                        .on_key_down(Self::on_press_key(
                            move |this, cx| this.revoke_account_session(key_sid.clone(), cx),
                            cx,
                        ));
                }
                self.application_target(
                    move || {
                        SettingsTarget::Account(AccountTarget::SessionRevoke(revoke_target_sid))
                    },
                    btn,
                )
            } else {
                let mut btn = widgets::danger_outline_button(button_id)
                    .debug_selector(move || debug_id.to_string())
                    .flex_none()
                    .py_1()
                    .px_2p5()
                    .tab_index(SESSIONS_TAB_INDEX)
                    .child(label);
                if action_disabled {
                    btn = btn.opacity(0.5);
                } else {
                    let click_sid = sid.clone();
                    let key_sid = sid.clone();
                    btn = btn
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.revoke_account_session(click_sid.clone(), cx);
                        }))
                        .on_key_down(Self::on_press_key(
                            move |this, cx| this.revoke_account_session(key_sid.clone(), cx),
                            cx,
                        ));
                }
                self.application_target(
                    move || {
                        SettingsTarget::Account(AccountTarget::SessionRevoke(revoke_target_sid))
                    },
                    btn,
                )
            };

            let actions = div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .when(is_confirming, |actions| {
                    let cancel_id = SharedString::from(format!(
                        "account-session-cancel-revoke-{}",
                        row.session_id
                    ));
                    let cancel_debug_id = cancel_id.clone();
                    let cancel_sid = sid.clone();
                    actions.child(
                        self.application_target(
                            move || {
                                SettingsTarget::Account(AccountTarget::SessionCancelRevoke(
                                    cancel_sid,
                                ))
                            },
                            widgets::ghost_button(cancel_id)
                                .debug_selector(move || cancel_debug_id.to_string())
                                .py_1()
                                .px_2()
                                .tab_index(SESSIONS_TAB_INDEX)
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.cancel_revoke_account_session(cx);
                                }))
                                .on_key_down(Self::on_press_key(
                                    Self::cancel_revoke_account_session,
                                    cx,
                                ))
                                .child(text!(
                                    id = format!("session-cancel-revoke-label-{}", row.session_id),
                                    tr("settings-password-cancel")
                                )),
                        ),
                    )
                })
                .child(revoke_btn);
            card = card.child(actions);
        }

        card.into_any_element()
    }

    fn render_revoke_others_card(&self, cx: &mut Context<Self>) -> Div {
        let can_submit = self.sessions.can_revoke_others()
            && !self.sessions.revoking_others
            && self.sessions.revoking_id.is_none();
        let is_confirming = self.sessions.confirm_revoke_others;

        let mut left =
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .child(super::setting_copy(
                    self.sessions.revoke_others_title(),
                    self.sessions.revoke_others_subtitle(),
                ));

        if self.sessions.has_active_managed_hosts {
            left = left.child(
                self.application_target(
                    || SettingsTarget::Account(AccountTarget::SessionsIncludeManagedHosts),
                    widgets::checkbox(
                        "account-sessions-include-managed-hosts",
                        self.sessions.include_managed_hosts,
                        tr("settings-sessions-include-managed-hosts"),
                    )
                    .debug_selector(|| "account-sessions-include-managed-hosts".into())
                    .tab_index(SESSIONS_TAB_INDEX)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.toggle_sessions_include_managed_hosts(cx);
                    }))
                    .on_key_down(Self::on_press_key(
                        Self::toggle_sessions_include_managed_hosts,
                        cx,
                    )),
                ),
            );
        }

        let button_label = text!(self.sessions.revoke_others_button_label());
        let revoke_others_btn = if is_confirming || self.sessions.revoking_others {
            let mut button = widgets::danger_button("account-sessions-revoke-others")
                .debug_selector(|| "account-sessions-revoke-others".into())
                .flex_none()
                .py_1p5()
                .tab_index(SESSIONS_TAB_INDEX)
                .child(button_label);
            if can_submit {
                button = button
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.revoke_other_account_sessions(cx);
                    }))
                    .on_key_down(Self::on_press_key(Self::revoke_other_account_sessions, cx));
            } else {
                button = button.opacity(0.5);
            }
            self.application_target(
                || SettingsTarget::Account(AccountTarget::SessionsRevokeOthers),
                button,
            )
        } else {
            let mut button = widgets::secondary_button("account-sessions-revoke-others")
                .debug_selector(|| "account-sessions-revoke-others".into())
                .flex_none()
                .py_1p5()
                .tab_index(SESSIONS_TAB_INDEX)
                .child(button_label);
            if can_submit {
                button = button
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.revoke_other_account_sessions(cx);
                    }))
                    .on_key_down(Self::on_press_key(Self::revoke_other_account_sessions, cx));
            } else {
                button = button.opacity(0.5);
            }
            self.application_target(
                || SettingsTarget::Account(AccountTarget::SessionsRevokeOthers),
                button,
            )
        };

        let actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .when(is_confirming, |actions| {
                actions.child(
                    self.application_target(
                        || SettingsTarget::Account(AccountTarget::SessionsCancelRevokeOthers),
                        widgets::ghost_button("account-sessions-cancel-revoke-others")
                            .debug_selector(|| "account-sessions-cancel-revoke-others".into())
                            .py_1p5()
                            .px_2()
                            .tab_index(SESSIONS_TAB_INDEX)
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.cancel_revoke_other_account_sessions(cx);
                            }))
                            .on_key_down(Self::on_press_key(
                                Self::cancel_revoke_other_account_sessions,
                                cx,
                            ))
                            .child(text!(tr("settings-password-cancel"))),
                    ),
                )
            })
            .child(revoke_others_btn);

        widgets::card_row()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(left)
            .child(actions)
    }

    fn render_ended_sessions_block(&self, cx: &mut Context<Self>) -> Div {
        let mut block = div().flex().flex_col().gap_2().child(
            self.application_target(
                || SettingsTarget::Account(AccountTarget::SessionsEndedToggle),
                widgets::ghost_button("account-sessions-ended-toggle")
                    .debug_selector(|| "account-sessions-ended-toggle".into())
                    .self_start()
                    .py_1()
                    .px_2()
                    .tab_index(SESSIONS_TAB_INDEX)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.toggle_sessions_ended(cx);
                    }))
                    .on_key_down(Self::on_press_key(Self::toggle_sessions_ended, cx))
                    .child(text!(self.sessions.ended_toggle_label.clone())),
            ),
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
        let (primary_label, secondary_label) = session_row_labels(row);
        let mut title_row = div().flex().items_center().flex_wrap().gap_2().child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(gpui::rgb(theme::text_secondary()))
                .child(text!(
                    id = format!("session-ended-client-{}", row.session_id),
                    primary_label
                )),
        );
        if let Some(subtitle) = secondary_label {
            title_row = title_row.child(
                div()
                    .text_sm()
                    .text_color(gpui::rgb(theme::text_muted()))
                    .child(text!(
                        id = format!("session-ended-device-{}", row.session_id),
                        subtitle
                    )),
            );
        }
        title_row = title_row.child(session_status_badge(
            format!("session-ended-category-{}", row.session_id),
            row.category_label.clone(),
            theme::text_muted(),
        ));
        if let Some(reason) = &row.reason_label {
            title_row = title_row.child(session_status_badge(
                format!("session-ended-reason-{}", row.session_id),
                reason.clone(),
                theme::text_faint(),
            ));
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

/// Chooses the primary title and optional muted subtitle for a session row,
/// avoiding duplicating the category pill label (e.g. "Cloud sandbox") right
/// next to a named cloud sandbox.
fn session_row_labels(row: &SessionDisplayRow) -> (SharedString, Option<SharedString>) {
    match &row.device_name {
        Some(device_name) if row.client_label == row.category_label => (device_name.clone(), None),
        Some(device_name) if device_name == &row.client_label => (device_name.clone(), None),
        Some(device_name) => (device_name.clone(), Some(row.client_label.clone())),
        None => (row.client_label.clone(), None),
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
            is_active: None,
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
            "Cloud sandbox"
        );
        assert_eq!(client_app_label(None).as_ref(), "Maple session");
        assert_eq!(client_app_label(Some("unknown")).as_ref(), "Maple session");

        assert_eq!(category_label("user").as_ref(), "Device");
        assert_eq!(
            category_label("managed_work_host").as_ref(),
            "Cloud sandbox"
        );
    }

    #[test]
    fn is_session_active_prefers_server_computed_flag_over_skewed_client_clock() {
        let now = 1_750_000_000;
        let mut server_active_with_skewed_clock = sample_session(
            "skew-active",
            "user",
            false,
            Some("work"),
            now - 100,
            now - 10, // local clock thinks it expired
            None,
            None,
        );
        server_active_with_skewed_clock.is_active = Some(true);
        assert!(is_session_active(&server_active_with_skewed_clock, now));

        let mut server_ended_with_skewed_clock = sample_session(
            "skew-ended",
            "user",
            false,
            Some("work"),
            now - 100,
            now + 3600, // local clock thinks it's active
            None,
            None,
        );
        server_ended_with_skewed_clock.is_active = Some(false);
        assert!(!is_session_active(&server_ended_with_skewed_clock, now));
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
        assert_eq!(
            revocation_reason_label(Some(10), Some("session_limit_evicted")).as_ref(),
            "Signed out (session limit)"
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

        assert!(state.has_active_managed_hosts);
        assert!(!state.include_managed_hosts);
        assert!(state.can_revoke_others());
    }

    #[test]
    fn revoke_others_stays_available_whenever_active_sessions_exist_and_resets_sandbox_checkbox() {
        let _guard = TestLocalizationGuard::enable();
        let now = chrono::Utc::now().timestamp();
        let messages = MessageCache::default();
        let mut state = SessionsState::new();
        assert!(!state.can_revoke_others());

        // Even with only the current durable session (e.g. to revoke invisible
        // pre-rollout legacy tokens), Sign out other devices remains available.
        state.set_sessions(
            vec![sample_session(
                "current-work",
                "user",
                true,
                Some("work"),
                now - 50,
                now + 3600,
                None,
                None,
            )],
            &messages,
        );
        assert!(!state.has_active_managed_hosts);
        assert!(!state.include_managed_hosts);
        assert!(state.can_revoke_others());

        // When a cloud sandbox is active, include_managed_hosts defaults false
        // and resets to false if active cloud sandboxes drop to 0.
        state.set_sessions(
            vec![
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
            ],
            &messages,
        );
        assert!(state.has_active_managed_hosts);
        assert!(!state.include_managed_hosts);
        assert!(state.can_revoke_others());

        state.include_managed_hosts = true;
        state.set_sessions(
            vec![sample_session(
                "current-work",
                "user",
                true,
                Some("work"),
                now - 50,
                now + 3600,
                None,
                None,
            )],
            &messages,
        );
        assert!(!state.has_active_managed_hosts);
        assert!(!state.include_managed_hosts);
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

    #[test]
    fn revoke_others_copy_warns_legacy_caller_without_current_session() {
        let _guard = TestLocalizationGuard::enable();
        let now = chrono::Utc::now().timestamp();
        let messages = MessageCache::default();
        let mut state = SessionsState::new();

        // Caller with a durable current session gets the standard "other devices" copy.
        state.set_sessions(
            vec![
                sample_session(
                    "current-work",
                    "user",
                    true,
                    Some("work"),
                    now - 10,
                    now + 3600,
                    None,
                    None,
                ),
                sample_session(
                    "other-chat",
                    "user",
                    false,
                    Some("chat"),
                    now - 20,
                    now + 3600,
                    None,
                    None,
                ),
            ],
            &messages,
        );
        assert!(state.has_current_session());
        assert_eq!(
            state.revoke_others_title().as_ref(),
            "Sign out other devices"
        );
        assert!(
            state
                .revoke_others_subtitle()
                .contains("keeping this device signed in")
        );
        assert_eq!(
            state.revoke_others_button_label().as_ref(),
            "Sign out other devices"
        );
        state.confirm_revoke_others = true;
        assert_eq!(
            state.revoke_others_button_label().as_ref(),
            "Confirm sign out"
        );

        // Legacy pre-M1 caller (active rows exist, but none has is_current == true)
        // must explicitly warn that this device will also be signed out.
        state.set_sessions(
            vec![sample_session(
                "other-chat",
                "user",
                false,
                Some("chat"),
                now - 20,
                now + 3600,
                None,
                None,
            )],
            &messages,
        );
        assert!(!state.has_current_session());
        assert!(state.can_revoke_others());
        assert_eq!(
            state.revoke_others_title().as_ref(),
            "Sign out all devices (including this one)"
        );
        assert!(
            state
                .revoke_others_subtitle()
                .contains("including this one")
        );
        assert!(
            !state
                .revoke_others_subtitle()
                .contains("keeping this device signed in")
        );
        assert_eq!(
            state.revoke_others_button_label().as_ref(),
            "Sign out all devices (including this one)"
        );
        state.confirm_revoke_others = true;
        assert_eq!(
            state.revoke_others_button_label().as_ref(),
            "Confirm sign out (including this device)"
        );
    }

    #[test]
    fn stale_load_response_is_ignored_after_post_revoke_reload() {
        let _guard = TestLocalizationGuard::enable();
        let now = chrono::Utc::now().timestamp();
        let messages = MessageCache::default();
        let mut state = SessionsState::new();

        let current = sample_session(
            "current-work",
            "user",
            true,
            Some("work"),
            now - 10,
            now + 3600,
            None,
            None,
        );
        let revoked_other = sample_session(
            "other-chat",
            "user",
            false,
            Some("chat"),
            now - 20,
            now + 3600,
            None,
            None,
        );

        // Start an earlier manual refresh (gen 1), then supersede it with a
        // post-revoke reload (gen 2) while gen 1 is still in flight.
        let gen1 = state.begin_load();
        assert!(state.loading);
        let gen2 = state.begin_load();
        assert!(gen2 > gen1);
        assert!(state.loading);

        // If gen 1 arrives first with pre-revoke data, it must be ignored and
        // keep loading == true while gen 2 is still in flight.
        assert!(!state.finish_load(
            gen1,
            Ok(vec![current.clone(), revoked_other.clone()]),
            &messages,
        ));
        assert!(state.loading);
        assert!(state.active.is_empty());

        // Gen 2 arrives with post-revoke truth.
        assert!(state.finish_load(gen2, Ok(vec![current.clone()]), &messages));
        assert!(!state.loading);
        assert_eq!(state.active.len(), 1);
        assert_eq!(state.active[0].session_id, "current-work");

        // Even a late gen 1 arrival after gen 2 finishes cannot overwrite gen 2.
        assert!(!state.finish_load(gen1, Ok(vec![current, revoked_other]), &messages));
        assert_eq!(state.active.len(), 1);
        assert_eq!(state.active[0].session_id, "current-work");
    }

    #[test]
    fn session_row_labels_omit_duplicate_cloud_sandbox_subtitle() {
        let _guard = TestLocalizationGuard::enable();
        let now = 1_750_000_000;
        let messages = MessageCache::default();
        let mut state = SessionsState::new();
        let mut named_work = sample_session(
            "named-work",
            "user",
            false,
            Some("work"),
            now - 10,
            now + 3600,
            None,
            None,
        );
        named_work.device_name = Some("Studio Mac".to_owned());
        state.raw = Some(vec![
            named_work,
            sample_session(
                "host-named",
                CATEGORY_MANAGED_WORK_HOST,
                false,
                Some(CATEGORY_MANAGED_WORK_HOST),
                now - 20,
                now + 3600,
                None,
                None,
            ),
            sample_session(
                "plain-research",
                "user",
                true,
                Some("chat"),
                now - 30,
                now + 3600,
                None,
                None,
            ),
        ]);
        state.rebuild_rows_at(now, &messages);

        let host_row = state
            .active
            .iter()
            .find(|r| r.session_id == "host-named")
            .unwrap();
        assert_eq!(
            session_row_labels(host_row),
            (SharedString::from("Work Sandbox"), None)
        );

        let named_work_row = state
            .active
            .iter()
            .find(|r| r.session_id == "named-work")
            .unwrap();
        assert_eq!(
            session_row_labels(named_work_row),
            (
                SharedString::from("Studio Mac"),
                Some(SharedString::from("Maple Work"))
            )
        );

        let plain_row = state
            .active
            .iter()
            .find(|r| r.session_id == "plain-research")
            .unwrap();
        assert_eq!(
            session_row_labels(plain_row),
            (SharedString::from("Maple Research"), None)
        );
    }
}
