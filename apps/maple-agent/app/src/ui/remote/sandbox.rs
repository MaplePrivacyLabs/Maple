//! Guided cloud sandbox provider strip and prominent cloud computer cards
//! inside Settings → Remote computers.

use crate::sandbox::{
    SandboxAction, SandboxActionRequest, SandboxActionResult, SandboxCreateRequest,
    SandboxListResponse,
};
use crate::ui::i18n::{UiText, tr, tr_args};
use crate::ui::icons::icon;
use crate::ui::popup::{Menu, MenuItem, Placement};
use crate::ui::remote::RemoteScreen;
use crate::ui::{settings::setting_copy, task, text_input::TextInput, theme, widgets};
use gpui::{
    ClipboardItem, Context, Div, Entity, Focusable, SharedString, Window, div, prelude::*, px,
};
use maple_agent::sandbox::{
    PrivacyTier, ProviderPowerState, SandboxComputerView, SandboxProviderKind,
    SandboxProviderStatus,
};
use std::time::{Duration, Instant};

const NOTICE_TTL: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExeSetupFlow {
    /// Guided zero-Terminal 2-step SSH key flow (default).
    SetupKey,
    /// Optional scoped `exe1.` API token flow.
    ApiToken,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SandboxBusy {
    Refreshing,
    GeneratingKey,
    ConnectingProvider,
    VerifyingProvider,
    DisconnectingProvider,
    Creating {
        name: Option<String>,
    },
    CardAction {
        resource_key: String,
        action: SandboxAction,
    },
}

pub(super) struct SandboxUiState {
    /// UI-only gate from the `cloud_computers` feature flag (`None` until loaded;
    /// fails closed so the Cloud computers section stays hidden when off or unreachable).
    pub(super) feature_flag: Option<bool>,
    flag_checking: bool,
    pub(super) providers: Vec<SandboxProviderStatus>,
    pub(super) computers: Vec<SandboxComputerView>,
    pub(super) loaded: bool,
    busy: Option<SandboxBusy>,
    pub(super) error: Option<String>,
    notice: Option<(UiText, Instant)>,
    /// Active guided setup flow while connecting `exe.dev` (either/or, never both).
    exe_setup: Option<ExeSetupFlow>,
    /// Expandable "New cloud computer" strip when at least one provider is connected.
    creating_form_open: bool,
    /// Read-only view of the saved `exe0.` public key when already connected.
    show_setup_key: bool,
    confirm_disconnect: Option<SandboxProviderKind>,
    confirm_delete: Option<String>,
    token_input: Entity<TextInput>,
    create_name_input: Entity<TextInput>,
}

impl SandboxUiState {
    pub(super) fn new(cx: &mut Context<RemoteScreen>) -> Self {
        let weak_token = cx.entity().downgrade();
        let token_input = cx.new(|cx| {
            TextInput::localized("settings-sandbox-exe-token-placeholder", cx)
                .masked()
                .on_enter(move |_, _, cx| {
                    let weak = weak_token.clone();
                    cx.defer(move |cx| {
                        weak.update(cx, |screen: &mut RemoteScreen, cx| {
                            screen.sandbox_save_exe_token(cx)
                        })
                        .ok();
                    });
                })
        });
        let weak_create = cx.entity().downgrade();
        let create_name_input = cx.new(|cx| {
            TextInput::localized("settings-sandbox-create-name-placeholder", cx).on_enter(
                move |_, _, cx| {
                    let weak = weak_create.clone();
                    cx.defer(move |cx| {
                        weak.update(cx, |screen: &mut RemoteScreen, cx| {
                            screen.sandbox_create_computer(SandboxProviderKind::ExeDev, cx)
                        })
                        .ok();
                    });
                },
            )
        });
        Self {
            feature_flag: None,
            flag_checking: false,
            providers: Vec::new(),
            computers: Vec::new(),
            loaded: false,
            busy: None,
            error: None,
            notice: None,
            exe_setup: None,
            creating_form_open: false,
            show_setup_key: false,
            confirm_disconnect: None,
            confirm_delete: None,
            token_input,
            create_name_input,
        }
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.feature_flag == Some(true)
    }

    pub(super) fn is_managed_endpoint(&self, endpoint_id: &str) -> bool {
        if !self.is_enabled() {
            return false;
        }
        self.computers.iter().any(|c| {
            c.linked_endpoint_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(endpoint_id))
        })
    }

    fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    fn set_notice(&mut self, text: UiText) {
        self.notice = Some((text, Instant::now() + NOTICE_TTL));
    }

    /// Expire transient success notices on the existing 1-second screen tick.
    /// Returns `true` when the view should repaint.
    pub(super) fn tick(&mut self, now: Instant) -> bool {
        if self
            .notice
            .as_ref()
            .is_some_and(|(_, deadline)| *deadline <= now)
        {
            self.notice = None;
            return true;
        }
        false
    }
}

impl RemoteScreen {
    /// Checks the UI-only `cloud_computers` feature flag for the signed-in account.
    /// Fails closed (hidden) on error without surfacing an error banner, and retries
    /// on the next screen activation or explicit refresh.
    pub(super) fn check_cloud_computers_flag(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.sandbox.flag_checking {
            return;
        }
        if !force && self.sandbox.feature_flag.is_some() {
            return;
        }
        self.sandbox.flag_checking = true;
        let backend = self.backend.clone();
        let bridge = task::call(
            &self.backend,
            async move {
                backend
                    .sandbox_setting::<bool>("sandbox_feature_enabled", ())
                    .await
            },
            cx,
            move |screen, result, cx| {
                screen.sandbox.flag_checking = false;
                match result {
                    Ok(true) => {
                        let was_enabled = screen.sandbox.is_enabled();
                        screen.sandbox.feature_flag = Some(true);
                        if !was_enabled || !screen.sandbox.loaded || force {
                            screen.refresh_sandboxes(cx);
                        }
                        cx.notify();
                    }
                    Ok(false) => {
                        screen.sandbox.feature_flag = Some(false);
                        screen.sandbox.providers.clear();
                        screen.sandbox.computers.clear();
                        screen.sandbox.loaded = false;
                        screen.sandbox.error = None;
                        screen.sandbox.notice = None;
                        cx.notify();
                    }
                    Err(error) => {
                        log::debug!("Could not load cloud_computers feature flag: {error}");
                        // Fail closed without disturbing an already-loaded section on transient
                        // refresh errors; when unknown, stay None so the next visit retries.
                    }
                }
            },
        );
        task::retain(&self.bridges, bridge);
    }

    pub(super) fn refresh_sandboxes(&mut self, cx: &mut Context<Self>) {
        if !self.sandbox.is_enabled() || self.sandbox.is_busy() {
            return;
        }
        self.sandbox.busy = Some(SandboxBusy::Refreshing);
        self.sandbox.error = None;
        let backend = self.backend.clone();
        let bridge = task::call(
            &self.backend,
            async move {
                backend
                    .sandbox_setting::<SandboxListResponse>("sandbox_list", ())
                    .await
            },
            cx,
            move |screen, result, cx| {
                screen.sandbox.busy = None;
                screen.sandbox.loaded = true;
                match result {
                    Ok(list) => {
                        screen.sandbox.providers = list.providers;
                        screen.sandbox.computers = list.computers;
                        screen.sandbox.error = list.sync_error;
                    }
                    Err(error) => screen.sandbox.error = Some(error),
                }
                cx.notify();
            },
        );
        task::retain(&self.bridges, bridge);
        cx.notify();
    }

    fn start_exe_setup(&mut self, cx: &mut Context<Self>) {
        if self.sandbox.is_busy() {
            return;
        }
        self.sandbox.error = None;
        self.sandbox.notice = None;
        self.sandbox.exe_setup = Some(ExeSetupFlow::SetupKey);
        let already_has_key = self
            .sandbox
            .providers
            .iter()
            .find(|p| p.provider_kind == SandboxProviderKind::ExeDev)
            .and_then(|p| p.setup_public_key.as_ref())
            .is_some();
        if !already_has_key {
            self.sandbox_init_exe_key(false, cx);
        } else {
            cx.notify();
        }
    }

    fn sandbox_init_exe_key(&mut self, regenerate: bool, cx: &mut Context<Self>) {
        if self.sandbox.is_busy() {
            return;
        }
        self.sandbox.busy = Some(SandboxBusy::GeneratingKey);
        self.sandbox.error = None;
        self.sandbox.notice = None;
        let backend = self.backend.clone();
        let bridge = task::call(
            &self.backend,
            async move {
                backend
                    .sandbox_setting::<SandboxProviderStatus>(
                        "sandbox_exe_init_key",
                        serde_json::json!([regenerate]),
                    )
                    .await
            },
            cx,
            move |screen, result, cx| {
                screen.sandbox.busy = None;
                match result {
                    Ok(status) => {
                        screen.upsert_provider_status(status);
                        screen.sandbox.exe_setup = Some(ExeSetupFlow::SetupKey);
                    }
                    Err(error) => screen.sandbox.error = Some(error),
                }
                cx.notify();
            },
        );
        task::retain(&self.bridges, bridge);
        cx.notify();
    }

    fn sandbox_save_exe_token(&mut self, cx: &mut Context<Self>) {
        if self.sandbox.is_busy() {
            return;
        }
        let token = self.sandbox.token_input.read(cx).text().trim().to_owned();
        if token.is_empty() {
            self.sandbox.error = Some(tr("settings-sandbox-enter-token").to_string());
            cx.notify();
            return;
        }
        self.sandbox.busy = Some(SandboxBusy::ConnectingProvider);
        self.sandbox.error = None;
        self.sandbox.notice = None;
        let backend = self.backend.clone();
        let bridge = task::call(
            &self.backend,
            async move {
                backend
                    .sandbox_setting::<SandboxProviderStatus>(
                        "sandbox_exe_save_token",
                        serde_json::json!([token]),
                    )
                    .await
            },
            cx,
            move |screen, result, cx| {
                screen.sandbox.busy = None;
                match result {
                    Ok(status) => {
                        screen.sandbox.token_input.update(cx, |input, cx| {
                            input.clear(cx);
                        });
                        screen.upsert_provider_status(status);
                        screen.sandbox.exe_setup = None;
                        screen
                            .sandbox
                            .set_notice(UiText::key("settings-sandbox-provider-connected"));
                        screen.refresh_sandboxes(cx);
                    }
                    Err(error) => screen.sandbox.error = Some(error),
                }
                cx.notify();
            },
        );
        task::retain(&self.bridges, bridge);
        cx.notify();
    }

    fn sandbox_verify_provider(&mut self, kind: SandboxProviderKind, cx: &mut Context<Self>) {
        if self.sandbox.is_busy() {
            return;
        }
        self.sandbox.busy = Some(SandboxBusy::VerifyingProvider);
        self.sandbox.error = None;
        self.sandbox.notice = None;
        let backend = self.backend.clone();
        let bridge = task::call(
            &self.backend,
            async move {
                backend
                    .sandbox_setting::<SandboxProviderStatus>(
                        "sandbox_provider_verify",
                        serde_json::json!([kind]),
                    )
                    .await
            },
            cx,
            move |screen, result, cx| {
                screen.sandbox.busy = None;
                match result {
                    Ok(status) => {
                        screen.upsert_provider_status(status);
                        screen.sandbox.exe_setup = None;
                        screen.sandbox.show_setup_key = false;
                        screen
                            .sandbox
                            .set_notice(UiText::key("settings-sandbox-connection-verified"));
                        screen.refresh_sandboxes(cx);
                    }
                    Err(error) => screen.sandbox.error = Some(error),
                }
                cx.notify();
            },
        );
        task::retain(&self.bridges, bridge);
        cx.notify();
    }

    fn sandbox_disconnect_provider(&mut self, kind: SandboxProviderKind, cx: &mut Context<Self>) {
        if self.sandbox.is_busy() {
            return;
        }
        self.sandbox.busy = Some(SandboxBusy::DisconnectingProvider);
        self.sandbox.confirm_disconnect = None;
        self.sandbox.creating_form_open = false;
        self.sandbox.error = None;
        self.sandbox.notice = None;
        let backend = self.backend.clone();
        let bridge = task::call(
            &self.backend,
            async move {
                backend
                    .sandbox_setting::<SandboxProviderStatus>(
                        "sandbox_provider_disconnect",
                        serde_json::json!([kind]),
                    )
                    .await
            },
            cx,
            move |screen, result, cx| {
                screen.sandbox.busy = None;
                match result {
                    Ok(status) => {
                        screen.upsert_provider_status(status);
                        screen.sandbox.exe_setup = None;
                        screen.sandbox.show_setup_key = false;
                        screen
                            .sandbox
                            .set_notice(UiText::key("settings-sandbox-provider-disconnected"));
                    }
                    Err(error) => screen.sandbox.error = Some(error),
                }
                cx.notify();
            },
        );
        task::retain(&self.bridges, bridge);
        cx.notify();
    }

    fn sandbox_create_computer(&mut self, kind: SandboxProviderKind, cx: &mut Context<Self>) {
        if self.sandbox.is_busy() {
            return;
        }
        let raw_name = self
            .sandbox
            .create_name_input
            .read(cx)
            .text()
            .trim()
            .to_owned();
        let name = (!raw_name.is_empty()).then_some(raw_name);
        self.sandbox.busy = Some(SandboxBusy::Creating { name: name.clone() });
        self.sandbox.creating_form_open = false;
        self.sandbox.error = None;
        self.sandbox.notice = None;
        let req = SandboxCreateRequest {
            provider_kind: kind,
            name,
        };
        let backend = self.backend.clone();
        let bridge = task::call(
            &self.backend,
            async move {
                backend
                    .sandbox_setting::<SandboxComputerView>(
                        "sandbox_create",
                        serde_json::json!([req]),
                    )
                    .await
            },
            cx,
            move |screen, result, cx| {
                screen.sandbox.busy = None;
                match result {
                    Ok(computer) => {
                        screen.sandbox.create_name_input.update(cx, |input, cx| {
                            input.clear(cx);
                        });
                        screen.sandbox.set_notice(UiText::message(
                            "settings-sandbox-created",
                            [("name", computer.display_name.into())],
                        ));
                        screen.refresh_sandboxes(cx);
                        screen.refresh(false, cx);
                    }
                    Err(error) => {
                        screen.sandbox.error = Some(error);
                        screen.refresh_sandboxes(cx);
                    }
                }
                cx.notify();
            },
        );
        task::retain(&self.bridges, bridge);
        cx.notify();
    }

    fn sandbox_run_action(
        &mut self,
        provider_kind: SandboxProviderKind,
        resource_key: String,
        action: SandboxAction,
        cx: &mut Context<Self>,
    ) {
        if self.sandbox.is_busy() {
            return;
        }
        self.sandbox.busy = Some(SandboxBusy::CardAction {
            resource_key: resource_key.clone(),
            action,
        });
        self.sandbox.confirm_delete = None;
        self.sandbox.error = None;
        self.sandbox.notice = None;
        let req = SandboxActionRequest {
            provider_kind,
            resource_key,
            action,
        };
        let backend = self.backend.clone();
        let bridge = task::call(
            &self.backend,
            async move {
                backend
                    .sandbox_setting::<SandboxActionResult>(
                        "sandbox_action",
                        serde_json::json!([req]),
                    )
                    .await
            },
            cx,
            move |screen, result, cx| {
                screen.sandbox.busy = None;
                match result {
                    Ok(outcome) => {
                        screen.sandbox.set_notice(UiText::key(match outcome.action {
                            SandboxAction::Pause => "settings-sandbox-paused-notice",
                            SandboxAction::Resume if outcome.cold_booted == Some(true) => {
                                "settings-sandbox-resumed-cold-notice"
                            }
                            SandboxAction::Resume => "settings-sandbox-resumed-notice",
                            SandboxAction::Restart => "settings-sandbox-restarted-notice",
                            SandboxAction::Upgrade => "settings-sandbox-upgraded-notice",
                            SandboxAction::Reauthorize => "settings-sandbox-reauthorized-notice",
                            SandboxAction::Delete => "settings-sandbox-deleted-notice",
                        }));
                        screen.refresh_sandboxes(cx);
                        if matches!(
                            outcome.action,
                            SandboxAction::Reauthorize | SandboxAction::Delete
                        ) {
                            screen.refresh(false, cx);
                        }
                    }
                    Err(error) => screen.sandbox.error = Some(error),
                }
                cx.notify();
            },
        );
        task::retain(&self.bridges, bridge);
        cx.notify();
    }

    fn upsert_provider_status(&mut self, status: SandboxProviderStatus) {
        if let Some(existing) = self
            .sandbox
            .providers
            .iter_mut()
            .find(|p| p.provider_kind == status.provider_kind)
        {
            *existing = status;
        } else {
            self.sandbox.providers.push(status);
        }
    }

    pub(super) fn render_cloud_sandboxes(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let exe_status = self
            .sandbox
            .providers
            .iter()
            .find(|p| p.provider_kind == SandboxProviderKind::ExeDev);
        let any_connected = self.sandbox.providers.iter().any(|p| p.connected);
        let busy = self.sandbox.is_busy();
        let creating_name = match &self.sandbox.busy {
            Some(SandboxBusy::Creating { name }) => Some(name.clone()),
            _ => None,
        };

        div()
            .id("cloud-sandboxes-section")
            .debug_selector(|| "cloud-sandboxes-section".to_owned())
            .flex()
            .flex_col()
            .gap_3()
            // Section header with the single primary "+ New computer" action once
            // any provider is connected.
            .child(
                div()
                    .pt_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(setting_copy(
                        tr("settings-sandbox-cloud-computers"),
                        tr("settings-sandbox-cloud-computers-subtitle"),
                    ))
                    .when(
                        any_connected && !busy && !self.sandbox.creating_form_open,
                        |row| {
                            row.child(
                                widgets::default_button("sandbox-open-create-exe")
                                    .debug_selector(|| "sandbox-open-create-exe".to_owned())
                                    .aria_label(tr("settings-sandbox-new-computer"))
                                    .child(tr("settings-sandbox-new-computer"))
                                    .on_click(cx.listener(|screen, _, window, cx| {
                                        screen.sandbox.creating_form_open = true;
                                        screen.sandbox.error = None;
                                        screen.sandbox.notice = None;
                                        window.focus(
                                            &screen.sandbox.create_name_input.focus_handle(cx),
                                            cx,
                                        );
                                        cx.notify();
                                    })),
                            )
                        },
                    ),
            )
            // Quiet, transient inline feedback (no heavy dismissable alert boxes).
            .when_some(self.sandbox.error.as_ref(), |view, error| {
                view.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded(theme::RADIUS_SM)
                        .border_1()
                        .border_color(gpui::rgb(theme::status_error()))
                        .text_xs()
                        .text_color(gpui::rgb(theme::status_error()))
                        .child(error.clone()),
                )
            })
            .when_some(self.sandbox.notice.as_ref(), |view, (notice, _)| {
                view.child(
                    div()
                        .text_xs()
                        .text_color(gpui::rgb(theme::status_success()))
                        .child(notice.to_string()),
                )
            })
            // Visually distinct, compact Providers container (designed to hold
            // exe.dev + future Tinfoil Bunkers rows cleanly apart from computer cards).
            .child(self.render_providers_strip(exe_status, window, cx))
            // Inline create strip (only while creating).
            .when(
                any_connected && self.sandbox.creating_form_open && creating_name.is_none(),
                |view| view.child(self.render_create_sandbox_strip(cx)),
            )
            .when_some(creating_name, |view, name| {
                view.child(self.render_creating_progress_card(name.as_deref()))
            })
            // Prominent cloud computer cards (clearly distinct from the providers strip).
            .children(
                self.sandbox
                    .computers
                    .iter()
                    .map(|computer| self.render_sandbox_computer_card(computer, window, cx)),
            )
    }

    /// Subtle, compact providers bar — intentionally lighter and flatter than
    /// computer cards so provider accounts never visually blend with computers.
    fn render_providers_strip(
        &self,
        exe_status: Option<&SandboxProviderStatus>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(gpui::rgb(theme::text_muted()))
                    .child(tr("settings-sandbox-providers-heading")),
            )
            .child(
                div()
                    .rounded(theme::RADIUS_MD)
                    .bg(gpui::rgb(theme::bg_sidebar()))
                    .border_1()
                    .border_color(gpui::rgb(theme::border_subtle()))
                    .px_3()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.render_exe_provider_row(exe_status, window, cx)),
            )
    }

    fn render_exe_provider_row(
        &self,
        status: Option<&SandboxProviderStatus>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let connected = status.is_some_and(|s| s.connected);
        let setup_key = status.and_then(|s| s.setup_public_key.as_deref());
        let setup_url = status
            .and_then(|s| s.setup_url.as_deref())
            .unwrap_or("https://exe.dev/settings");
        let confirming_disconnect =
            self.sandbox.confirm_disconnect == Some(SandboxProviderKind::ExeDev);
        let provider_busy_label = match &self.sandbox.busy {
            Some(SandboxBusy::Refreshing) => Some(tr("settings-sandbox-loading")),
            Some(SandboxBusy::GeneratingKey) => Some(tr("settings-sandbox-generating-key")),
            Some(SandboxBusy::ConnectingProvider) => Some(tr("settings-sandbox-connecting")),
            Some(SandboxBusy::VerifyingProvider) => Some(tr("settings-sandbox-testing")),
            Some(SandboxBusy::DisconnectingProvider) => Some(tr("settings-sandbox-disconnecting")),
            _ => None,
        };

        let dot_color = if provider_busy_label.is_some() {
            theme::accent()
        } else if connected {
            theme::status_success()
        } else {
            theme::text_faint()
        };

        let tier_summary = match status.and_then(|s| s.account_label.as_deref()) {
            Some(label) if connected => tr_args(
                "settings-sandbox-exe-connected-detail",
                [("account", label.to_owned().into())],
            )
            .to_string(),
            _ => tr("settings-sandbox-tier-standard-cloud").to_string(),
        };

        let row_actions = if confirming_disconnect {
            div()
        } else if connected {
            let busy = self.sandbox.is_busy();
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(gpui::rgb(if provider_busy_label.is_some() {
                            theme::accent()
                        } else {
                            theme::status_success()
                        }))
                        .child(
                            provider_busy_label.unwrap_or_else(|| tr("settings-sandbox-connected")),
                        ),
                )
                .child(self.render_exe_provider_menu(setup_key.is_some(), busy, window, cx))
        } else if self.sandbox.exe_setup.is_some() {
            div().child(
                widgets::ghost_button("sandbox-cancel-exe-setup")
                    .aria_label(tr("settings-remote-cancel"))
                    .child(tr("settings-remote-cancel"))
                    .on_click(cx.listener(|screen, _, _, cx| {
                        if !screen.sandbox.is_busy() {
                            screen.sandbox.exe_setup = None;
                            screen.sandbox.error = None;
                            screen.sandbox.token_input.update(cx, |i, cx| i.clear(cx));
                            cx.notify();
                        }
                    })),
            )
        } else {
            div().child(
                widgets::secondary_button("sandbox-connect-exe")
                    .debug_selector(|| "sandbox-connect-exe".to_owned())
                    .aria_label(tr("settings-sandbox-connect-provider"))
                    .child(tr("settings-sandbox-connect-provider"))
                    .on_click(cx.listener(|screen, _, _, cx| {
                        screen.start_exe_setup(cx);
                    })),
            )
        };

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                div()
                                    .size(px(7.))
                                    .rounded_full()
                                    .flex_none()
                                    .bg(gpui::rgb(dot_color)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(gpui::rgb(theme::text_primary()))
                                    .child("exe.dev"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(gpui::rgb(theme::text_muted()))
                                    .child(tier_summary),
                            ),
                    )
                    .child(row_actions),
            )
            .when(confirming_disconnect, |row| {
                row.child(
                    div()
                        .pt_2()
                        .border_t_1()
                        .border_color(gpui::rgb(theme::border_subtle()))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            div()
                                .text_xs()
                                .text_color(gpui::rgb(theme::text_secondary()))
                                .child(tr("settings-sandbox-disconnect-warning")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    widgets::danger_button("sandbox-confirm-disconnect-exe")
                                        .debug_selector(|| {
                                            "sandbox-confirm-disconnect-exe".to_owned()
                                        })
                                        .aria_label(tr("settings-sandbox-confirm-disconnect"))
                                        .child(tr("settings-sandbox-confirm-disconnect"))
                                        .on_click(cx.listener(|screen, _, _, cx| {
                                            screen.sandbox_disconnect_provider(
                                                SandboxProviderKind::ExeDev,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    widgets::ghost_button("sandbox-cancel-disconnect-exe")
                                        .aria_label(tr("settings-remote-cancel"))
                                        .child(tr("settings-remote-cancel"))
                                        .on_click(cx.listener(|screen, _, _, cx| {
                                            screen.sandbox.confirm_disconnect = None;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
            .when(
                !connected && self.sandbox.exe_setup == Some(ExeSetupFlow::SetupKey),
                |row| row.child(self.render_exe_setup_key_flow(setup_key, setup_url, cx)),
            )
            .when(
                !connected && self.sandbox.exe_setup == Some(ExeSetupFlow::ApiToken),
                |row| row.child(self.render_exe_token_flow(cx)),
            )
            .when(
                connected && self.sandbox.show_setup_key && setup_key.is_some(),
                |row| {
                    let key_str = setup_key.unwrap_or_default().to_owned();
                    let key_for_copy = key_str.clone();
                    row.child(
                        div()
                            .pt_2()
                            .border_t_1()
                            .border_color(gpui::rgb(theme::border_subtle()))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(gpui::rgb(theme::text_muted()))
                                            .child(tr("settings-sandbox-saved-setup-key")),
                                    )
                                    .child(
                                        widgets::ghost_button("sandbox-hide-saved-key")
                                            .aria_label(tr("settings-sandbox-hide-key"))
                                            .child(tr("settings-sandbox-hide-key"))
                                            .on_click(cx.listener(|screen, _, _, cx| {
                                                screen.sandbox.show_setup_key = false;
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .p_2()
                                    .rounded(theme::RADIUS_SM)
                                    .bg(gpui::rgb(theme::bg_code_block()))
                                    .text_xs()
                                    .font_family(crate::assets::FONT_MONO)
                                    .child(key_str),
                            )
                            .child(
                                div().flex().items_center().gap_2().child(
                                    widgets::secondary_button("sandbox-copy-saved-exe-key")
                                        .aria_label(tr("settings-sandbox-copy-key"))
                                        .child(tr("settings-sandbox-copy-key"))
                                        .on_click(cx.listener(move |screen, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                key_for_copy.clone(),
                                            ));
                                            screen.sandbox.set_notice(UiText::key(
                                                "settings-sandbox-key-copied",
                                            ));
                                            cx.notify();
                                        })),
                                ),
                            ),
                    )
                },
            )
    }

    fn render_exe_provider_menu(
        &self,
        has_setup_key: bool,
        busy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let menu_key = "sandbox-provider:exe_dev".to_owned();
        let open = self.popup.is_open(&menu_key);
        let menu = open.then(|| {
            let show_key = self.sandbox.show_setup_key;
            let mut menu = Menu::new("sandbox-provider-menu-exe", px(230.))
                .label(tr("settings-sandbox-provider-options"))
                .item(
                    MenuItem::new(
                        "sandbox-menu-refresh",
                        tr("settings-sandbox-refresh"),
                        move |screen: &mut Self, _, cx| screen.refresh_sandboxes(cx),
                    )
                    .icon("rotate-cw")
                    .enabled(!busy),
                )
                .item(
                    MenuItem::new(
                        "sandbox-menu-verify",
                        tr("settings-sandbox-test-connection"),
                        move |screen: &mut Self, _, cx| {
                            screen.sandbox_verify_provider(SandboxProviderKind::ExeDev, cx)
                        },
                    )
                    .icon("shield-check")
                    .enabled(!busy),
                );
            if has_setup_key {
                menu = menu.item(
                    MenuItem::new(
                        "sandbox-menu-toggle-key",
                        tr(if show_key {
                            "settings-sandbox-hide-key"
                        } else {
                            "settings-sandbox-show-key"
                        }),
                        move |screen: &mut Self, _, cx| {
                            screen.sandbox.show_setup_key = !show_key;
                            cx.notify();
                        },
                    )
                    .icon("copy"),
                );
            }
            menu = menu.separator().item(
                MenuItem::new(
                    "sandbox-menu-disconnect",
                    tr("settings-sandbox-disconnect"),
                    move |screen: &mut Self, _, cx| {
                        screen.sandbox.confirm_disconnect = Some(SandboxProviderKind::ExeDev);
                        cx.notify();
                    },
                )
                .icon("trash-2")
                .enabled(!busy),
            );
            self.popup.render(menu, Placement::BelowEnd, window, cx)
        });
        let toggle = menu_key.clone();
        div()
            .relative()
            .flex_none()
            .child(
                self.popup.trigger(
                    menu_key,
                    widgets::icon_button(
                        "sandbox-provider-more-exe",
                        "ellipsis",
                        tr("settings-sandbox-provider-options"),
                        px(16.),
                        theme::text_secondary(),
                    )
                    .debug_selector(|| "sandbox-provider-more-exe".to_owned()),
                    cx,
                    move |screen, _, cx| {
                        screen.popup.toggle(toggle.clone(), cx);
                    },
                ),
            )
            .children(menu)
    }

    fn render_exe_setup_key_flow(
        &self,
        setup_key: Option<&str>,
        setup_url: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let busy = self.sandbox.is_busy();
        let url_for_open = setup_url.to_owned();
        div()
            .pt_2()
            .border_t_1()
            .border_color(gpui::rgb(theme::border_subtle()))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(gpui::rgb(theme::text_secondary()))
                    .child(tr("settings-sandbox-exe-step1")),
            )
            .when_some(setup_key, |flow, key| {
                let key_str = key.to_owned();
                let key_for_copy = key_str.clone();
                flow.child(
                    div()
                        .p_2()
                        .rounded(theme::RADIUS_SM)
                        .bg(gpui::rgb(theme::bg_code_block()))
                        .text_xs()
                        .font_family(crate::assets::FONT_MONO)
                        .child(key_str),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            widgets::secondary_button("sandbox-copy-exe-key")
                                .debug_selector(|| "sandbox-copy-exe-key".to_owned())
                                .aria_label(tr("settings-sandbox-copy-key"))
                                .child(tr("settings-sandbox-copy-key"))
                                .on_click(cx.listener(move |screen, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        key_for_copy.clone(),
                                    ));
                                    screen
                                        .sandbox
                                        .set_notice(UiText::key("settings-sandbox-key-copied"));
                                    cx.notify();
                                })),
                        )
                        .child(
                            widgets::ghost_button("sandbox-open-exe-settings")
                                .debug_selector(|| "sandbox-open-exe-settings".to_owned())
                                .aria_label(tr("settings-sandbox-open-exe-security"))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(tr("settings-sandbox-open-exe-security"))
                                        .child(widgets::external_mark(theme::text_muted())),
                                )
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.open_url(&url_for_open);
                                })),
                        ),
                )
            })
            .when(setup_key.is_some(), |flow| {
                flow.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            div()
                                .text_xs()
                                .text_color(gpui::rgb(theme::text_secondary()))
                                .child(tr("settings-sandbox-exe-step2")),
                        )
                        .when(!busy, |row| {
                            row.child(
                                widgets::default_button("sandbox-verify-exe-key")
                                    .debug_selector(|| "sandbox-verify-exe-key".to_owned())
                                    .aria_label(tr("settings-sandbox-verify-connect"))
                                    .child(tr("settings-sandbox-verify-connect"))
                                    .on_click(cx.listener(|screen, _, _, cx| {
                                        screen.sandbox_verify_provider(
                                            SandboxProviderKind::ExeDev,
                                            cx,
                                        );
                                    })),
                            )
                        }),
                )
            })
            .child(
                div()
                    .pt_1()
                    .border_t_1()
                    .border_color(gpui::rgb(theme::border_subtle()))
                    .child(
                        widgets::ghost_button("sandbox-switch-to-token")
                            .debug_selector(|| "sandbox-switch-to-token".to_owned())
                            .aria_label(tr("settings-sandbox-prefer-token"))
                            .child(tr("settings-sandbox-prefer-token"))
                            .on_click(cx.listener(|screen, _, window, cx| {
                                if !screen.sandbox.is_busy() {
                                    screen.sandbox.exe_setup = Some(ExeSetupFlow::ApiToken);
                                    screen.sandbox.error = None;
                                    window.focus(&screen.sandbox.token_input.focus_handle(cx), cx);
                                    cx.notify();
                                }
                            })),
                    ),
            )
    }

    fn render_exe_token_flow(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.sandbox.is_busy();
        div()
            .pt_2()
            .border_t_1()
            .border_color(gpui::rgb(theme::border_subtle()))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(gpui::rgb(theme::text_secondary()))
                    .child(tr("settings-sandbox-exe-token-help")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        widgets::input_frame()
                            .flex_1()
                            .min_w_0()
                            .child(self.sandbox.token_input.clone()),
                    )
                    .when(!busy, |row| {
                        row.child(
                            widgets::default_button("sandbox-save-exe-token")
                                .debug_selector(|| "sandbox-save-exe-token".to_owned())
                                .aria_label(tr("settings-sandbox-connect-provider"))
                                .child(tr("settings-sandbox-connect-provider"))
                                .on_click(cx.listener(|screen, _, _, cx| {
                                    screen.sandbox_save_exe_token(cx);
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .pt_1()
                    .border_t_1()
                    .border_color(gpui::rgb(theme::border_subtle()))
                    .child(
                        widgets::ghost_button("sandbox-switch-to-key")
                            .debug_selector(|| "sandbox-switch-to-key".to_owned())
                            .aria_label(tr("settings-sandbox-prefer-key"))
                            .child(tr("settings-sandbox-prefer-key"))
                            .on_click(cx.listener(|screen, _, _, cx| {
                                screen.start_exe_setup(cx);
                            })),
                    ),
            )
    }

    fn render_create_sandbox_strip(&self, cx: &mut Context<Self>) -> Div {
        widgets::card_row()
            .flex()
            .flex_col()
            .gap_2()
            .child(setting_copy(
                tr("settings-sandbox-create-title"),
                tr("settings-sandbox-create-subtitle"),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        widgets::input_frame()
                            .flex_1()
                            .min_w(px(220.))
                            .child(self.sandbox.create_name_input.clone()),
                    )
                    .child(
                        widgets::default_button("sandbox-create-exe")
                            .debug_selector(|| "sandbox-create-exe".to_owned())
                            .aria_label(tr("settings-sandbox-create-button"))
                            .child(tr("settings-sandbox-create-button"))
                            .on_click(cx.listener(|screen, _, _, cx| {
                                screen.sandbox_create_computer(SandboxProviderKind::ExeDev, cx);
                            })),
                    )
                    .child(
                        widgets::ghost_button("sandbox-cancel-create-exe")
                            .aria_label(tr("settings-remote-cancel"))
                            .child(tr("settings-remote-cancel"))
                            .on_click(cx.listener(|screen, _, _, cx| {
                                screen.sandbox.creating_form_open = false;
                                screen
                                    .sandbox
                                    .create_name_input
                                    .update(cx, |i, cx| i.clear(cx));
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_creating_progress_card(&self, name: Option<&str>) -> Div {
        let title = match name {
            Some(name) => tr_args(
                "settings-sandbox-setting-up-named",
                [("name", name.to_owned().into())],
            )
            .to_string(),
            None => tr("settings-sandbox-setting-up").to_string(),
        };
        widgets::card_row()
            .border_color(gpui::rgb(theme::accent()))
            .flex()
            .items_center()
            .gap_3()
            .child(cloud_icon_tile(theme::accent()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(gpui::rgb(theme::text_primary()))
                                    .child(title),
                            )
                            .child(widgets::status_badge(
                                tr("settings-sandbox-in-progress"),
                                theme::accent(),
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(gpui::rgb(theme::text_secondary()))
                            .child(tr("settings-sandbox-creating-detail")),
                    ),
            )
    }

    fn render_sandbox_computer_card(
        &self,
        computer: &SandboxComputerView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let resource_key = computer.resource_key.clone();
        let provider_kind = computer.provider_kind;
        let confirming_delete = self.sandbox.confirm_delete.as_deref() == Some(&resource_key);
        let is_paired = computer
            .linked_endpoint_id
            .as_deref()
            .is_some_and(|ep| self.can_connect(ep));
        let card_busy_action = match &self.sandbox.busy {
            Some(SandboxBusy::CardAction {
                resource_key: active,
                action,
            }) if active == &resource_key => Some(*action),
            _ => None,
        };
        let any_busy = self.sandbox.is_busy();
        let needs_auth = computer.reauthorize_needed || computer.linked_endpoint_id.is_none();
        let is_paused = matches!(
            computer.power_state,
            ProviderPowerState::Paused | ProviderPowerState::Stopped
        );

        let provider_name = match computer.provider_kind {
            SandboxProviderKind::ExeDev => "exe.dev",
            SandboxProviderKind::TinfoilBunker => "Tinfoil",
        };
        let tier_label = match computer.capabilities.privacy_tier {
            PrivacyTier::StandardCloud => tr("settings-sandbox-tier-standard-cloud"),
            PrivacyTier::ConfidentialTee => tr("settings-sandbox-tier-confidential-tee"),
        };
        let location_line = match computer
            .region_display
            .as_deref()
            .or(computer.region.as_deref())
        {
            Some(region) => tr_args(
                "settings-sandbox-card-meta-provider-region",
                [
                    ("provider", provider_name.to_owned().into()),
                    ("region", region.to_owned().into()),
                    ("tier", tier_label.to_string().into()),
                ],
            )
            .to_string(),
            None => tr_args(
                "settings-sandbox-card-meta-provider",
                [
                    ("provider", provider_name.to_owned().into()),
                    ("tier", tier_label.to_string().into()),
                ],
            )
            .to_string(),
        };

        let (badge_label, badge_color, status_note): (SharedString, u32, String) =
            if let Some(action) = card_busy_action {
                match action {
                    SandboxAction::Pause => (
                        tr("settings-sandbox-badge-pausing"),
                        theme::accent(),
                        tr("settings-sandbox-pausing").to_string(),
                    ),
                    SandboxAction::Resume => (
                        tr("settings-sandbox-badge-resuming"),
                        theme::accent(),
                        tr("settings-sandbox-resuming").to_string(),
                    ),
                    SandboxAction::Restart => (
                        tr("settings-sandbox-badge-restarting"),
                        theme::accent(),
                        tr("settings-sandbox-restarting").to_string(),
                    ),
                    SandboxAction::Upgrade => (
                        tr("settings-sandbox-badge-upgrading"),
                        theme::accent(),
                        tr("settings-sandbox-upgrading").to_string(),
                    ),
                    SandboxAction::Reauthorize => (
                        tr("settings-sandbox-badge-authorizing"),
                        theme::accent(),
                        tr("settings-sandbox-reauthorizing").to_string(),
                    ),
                    SandboxAction::Delete => (
                        tr("settings-sandbox-badge-deleting"),
                        theme::status_error(),
                        tr("settings-sandbox-deleting").to_string(),
                    ),
                }
            } else if needs_auth {
                (
                    tr("settings-sandbox-badge-action-needed"),
                    theme::status_warning(),
                    tr("settings-sandbox-needs-auth-detail").to_string(),
                )
            } else {
                match computer.power_state {
                    ProviderPowerState::Paused | ProviderPowerState::Stopped => (
                        tr("settings-sandbox-power-paused"),
                        theme::text_muted(),
                        tr_args(
                            "settings-sandbox-paused-detail",
                            [("meta", location_line.into())],
                        )
                        .to_string(),
                    ),
                    ProviderPowerState::Provisioning => (
                        tr("settings-sandbox-power-provisioning"),
                        theme::accent(),
                        location_line,
                    ),
                    ProviderPowerState::WaitingForUnlock => (
                        tr("settings-sandbox-power-locked"),
                        theme::status_warning(),
                        location_line,
                    ),
                    ProviderPowerState::Error => (
                        tr("settings-sandbox-power-error"),
                        theme::status_error(),
                        location_line,
                    ),
                    ProviderPowerState::Running if is_paired => (
                        tr("settings-sandbox-badge-ready"),
                        theme::status_success(),
                        location_line,
                    ),
                    ProviderPowerState::Running => (
                        tr("settings-sandbox-power-running"),
                        theme::status_success(),
                        location_line,
                    ),
                    ProviderPowerState::Unknown => (
                        tr("settings-sandbox-power-unknown"),
                        theme::text_muted(),
                        location_line,
                    ),
                }
            };

        let icon_color = if card_busy_action.is_some() {
            theme::accent()
        } else if needs_auth {
            theme::status_warning()
        } else if is_paused {
            theme::text_muted()
        } else {
            theme::text_primary()
        };

        let right_actions = (!confirming_delete && card_busy_action.is_none()).then(|| {
            let primary_key = resource_key.clone();
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .when(!any_busy && needs_auth, |row| {
                    row.child(
                        widgets::default_button(SharedString::from(format!(
                            "sandbox-authorize-{resource_key}"
                        )))
                        .aria_label(tr("settings-sandbox-authorize"))
                        .child(tr("settings-sandbox-authorize"))
                        .on_click(cx.listener(
                            move |screen, _, _, cx| {
                                screen.sandbox_run_action(
                                    provider_kind,
                                    primary_key.clone(),
                                    SandboxAction::Reauthorize,
                                    cx,
                                );
                            },
                        )),
                    )
                })
                .when(
                    !any_busy && !needs_auth && computer.capabilities.supports_pause && is_paused,
                    |row| {
                        let key = resource_key.clone();
                        row.child(
                            widgets::default_button(SharedString::from(format!(
                                "sandbox-resume-{resource_key}"
                            )))
                            .aria_label(tr("settings-sandbox-resume"))
                            .child(tr("settings-sandbox-resume"))
                            .on_click(cx.listener(
                                move |screen, _, _, cx| {
                                    screen.sandbox_run_action(
                                        provider_kind,
                                        key.clone(),
                                        SandboxAction::Resume,
                                        cx,
                                    );
                                },
                            )),
                        )
                    },
                )
                .when(
                    !any_busy && !needs_auth && computer.capabilities.supports_pause && !is_paused,
                    |row| {
                        let key = resource_key.clone();
                        row.child(
                            widgets::secondary_button(SharedString::from(format!(
                                "sandbox-pause-{resource_key}"
                            )))
                            .aria_label(tr("settings-sandbox-pause"))
                            .child(tr("settings-sandbox-pause"))
                            .on_click(cx.listener(
                                move |screen, _, _, cx| {
                                    screen.sandbox_run_action(
                                        provider_kind,
                                        key.clone(),
                                        SandboxAction::Pause,
                                        cx,
                                    );
                                },
                            )),
                        )
                    },
                )
                .child(self.render_sandbox_computer_menu(computer, any_busy, window, cx))
        });

        widgets::card_row()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(cloud_icon_tile(icon_color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(gpui::rgb(theme::text_primary()))
                                            .child(computer.display_name.clone()),
                                    )
                                    .child(widgets::status_badge(badge_label, badge_color)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(gpui::rgb(
                                        if needs_auth && card_busy_action.is_none() {
                                            theme::status_warning()
                                        } else {
                                            theme::text_secondary()
                                        },
                                    ))
                                    .child(status_note),
                            ),
                    )
                    .children(right_actions),
            )
            .when(confirming_delete, |card| {
                let delete_key = resource_key.clone();
                card.child(
                    div()
                        .pt_2()
                        .border_t_1()
                        .border_color(gpui::rgb(theme::border_subtle()))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            div()
                                .text_xs()
                                .text_color(gpui::rgb(theme::status_error()))
                                .child(tr("settings-sandbox-delete-warning")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    widgets::danger_button(SharedString::from(format!(
                                        "sandbox-confirm-delete-{resource_key}"
                                    )))
                                    .aria_label(tr("settings-sandbox-confirm-delete"))
                                    .child(tr("settings-sandbox-confirm-delete"))
                                    .on_click(cx.listener(move |screen, _, _, cx| {
                                        screen.sandbox_run_action(
                                            provider_kind,
                                            delete_key.clone(),
                                            SandboxAction::Delete,
                                            cx,
                                        );
                                    })),
                                )
                                .child(
                                    widgets::ghost_button(SharedString::from(format!(
                                        "sandbox-cancel-delete-{resource_key}"
                                    )))
                                    .aria_label(tr("settings-remote-cancel"))
                                    .child(tr("settings-remote-cancel"))
                                    .on_click(cx.listener(|screen, _, _, cx| {
                                        screen.sandbox.confirm_delete = None;
                                        cx.notify();
                                    })),
                                ),
                        ),
                )
            })
    }

    fn render_sandbox_computer_menu(
        &self,
        computer: &SandboxComputerView,
        busy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let resource_key = computer.resource_key.clone();
        let provider_kind = computer.provider_kind;
        let menu_key = format!("sandbox-computer:{resource_key}");
        let open = self.popup.is_open(&menu_key);
        let menu = open.then(|| {
            let mut menu = Menu::new(
                SharedString::from(format!("sandbox-menu-{resource_key}")),
                px(230.),
            )
            .label(
                tr_args(
                    "settings-computer-options",
                    [("name", computer.display_name.clone().into())],
                )
                .to_string(),
            );
            if computer.capabilities.supports_restart {
                let key = resource_key.clone();
                menu = menu.item(
                    MenuItem::new(
                        SharedString::from(format!("sandbox-menu-restart-{resource_key}")),
                        tr("settings-sandbox-restart"),
                        move |screen: &mut Self, _, cx| {
                            screen.sandbox_run_action(
                                provider_kind,
                                key.clone(),
                                SandboxAction::Restart,
                                cx,
                            );
                        },
                    )
                    .icon("rotate-cw")
                    .enabled(!busy),
                );
            }
            if computer.capabilities.supports_upgrade {
                let key = resource_key.clone();
                menu = menu.item(
                    MenuItem::new(
                        SharedString::from(format!("sandbox-menu-upgrade-{resource_key}")),
                        tr("settings-sandbox-upgrade"),
                        move |screen: &mut Self, _, cx| {
                            screen.sandbox_run_action(
                                provider_kind,
                                key.clone(),
                                SandboxAction::Upgrade,
                                cx,
                            );
                        },
                    )
                    .icon("download")
                    .enabled(!busy),
                );
            }
            {
                let key = resource_key.clone();
                menu = menu.item(
                    MenuItem::new(
                        SharedString::from(format!("sandbox-menu-reauth-{resource_key}")),
                        tr("settings-sandbox-reauthorize"),
                        move |screen: &mut Self, _, cx| {
                            screen.sandbox_run_action(
                                provider_kind,
                                key.clone(),
                                SandboxAction::Reauthorize,
                                cx,
                            );
                        },
                    )
                    .icon("shield-check")
                    .enabled(!busy),
                );
            }
            let delete_key = resource_key.clone();
            menu = menu.separator().item(
                MenuItem::new(
                    SharedString::from(format!("sandbox-menu-delete-{resource_key}")),
                    tr("settings-sandbox-delete"),
                    move |screen: &mut Self, _, cx| {
                        screen.sandbox.confirm_delete = Some(delete_key.clone());
                        cx.notify();
                    },
                )
                .icon("trash-2")
                .enabled(!busy),
            );
            self.popup.render(menu, Placement::BelowEnd, window, cx)
        });
        let toggle = menu_key.clone();
        div()
            .relative()
            .flex_none()
            .child(
                self.popup.trigger(
                    menu_key,
                    widgets::icon_button(
                        SharedString::from(format!("sandbox-more-{resource_key}")),
                        "ellipsis",
                        tr("settings-remote-more"),
                        px(16.),
                        theme::text_secondary(),
                    )
                    .debug_selector({
                        let key = resource_key.clone();
                        move || format!("sandbox-more-{key}")
                    }),
                    cx,
                    move |screen, _, cx| {
                        screen.popup.toggle(toggle.clone(), cx);
                    },
                ),
            )
            .children(menu)
    }
}

fn cloud_icon_tile(color: u32) -> Div {
    div()
        .size(px(36.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .bg(gpui::rgb(theme::bg_sidebar_card()))
        .border_1()
        .border_color(gpui::rgb(theme::border_subtle()))
        .child(icon("globe", widgets::ROW_ICON, color))
}
