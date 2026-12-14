//! Cloud sandbox provider setup and lifecycle controls inside Settings → Remote computers.

use crate::sandbox::{
    SandboxAction, SandboxActionRequest, SandboxActionResult, SandboxCreateRequest,
    SandboxListResponse,
};
use crate::ui::i18n::{UiText, tr, tr_args};
use crate::ui::remote::RemoteScreen;
use crate::ui::{settings::setting_copy, task, text_input::TextInput, theme, widgets};
use gpui::{ClipboardItem, Context, Div, Entity, div, prelude::*, px};
use maple_agent::sandbox::{
    PrivacyTier, ProviderPowerState, SandboxComputerView, SandboxProviderKind,
    SandboxProviderStatus,
};

pub(super) struct SandboxUiState {
    pub(super) providers: Vec<SandboxProviderStatus>,
    pub(super) computers: Vec<SandboxComputerView>,
    pub(super) loaded: bool,
    pub(super) busy: Option<&'static str>,
    pub(super) active_resource_key: Option<String>,
    pub(super) error: Option<String>,
    pub(super) notice: Option<UiText>,
    pub(super) show_token_input: bool,
    pub(super) show_setup_key: bool,
    pub(super) confirm_disconnect: Option<SandboxProviderKind>,
    pub(super) confirm_delete: Option<String>,
    pub(super) token_input: Entity<TextInput>,
    pub(super) create_name_input: Entity<TextInput>,
}

impl SandboxUiState {
    pub(super) fn new(cx: &mut Context<RemoteScreen>) -> Self {
        let token_input = cx
            .new(|cx| TextInput::localized("settings-sandbox-exe-token-placeholder", cx).masked());
        let create_name_input =
            cx.new(|cx| TextInput::localized("settings-sandbox-create-name-placeholder", cx));
        Self {
            providers: Vec::new(),
            computers: Vec::new(),
            loaded: false,
            busy: None,
            active_resource_key: None,
            error: None,
            notice: None,
            show_token_input: false,
            show_setup_key: false,
            confirm_disconnect: None,
            confirm_delete: None,
            token_input,
            create_name_input,
        }
    }

    pub(super) fn is_managed_endpoint(&self, endpoint_id: &str) -> bool {
        self.computers.iter().any(|c| {
            c.linked_endpoint_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(endpoint_id))
        })
    }
}

impl RemoteScreen {
    pub(super) fn refresh_sandboxes(&mut self, cx: &mut Context<Self>) {
        if self.sandbox.busy.is_some() {
            return;
        }
        self.sandbox.busy = Some("settings-sandbox-loading");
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

    fn sandbox_init_exe_key(&mut self, regenerate: bool, cx: &mut Context<Self>) {
        if self.sandbox.busy.is_some() {
            return;
        }
        self.sandbox.busy = Some("settings-sandbox-generating-key");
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
                        screen.sandbox.show_setup_key = true;
                        screen.sandbox.show_token_input = false;
                        screen.sandbox.notice = Some(UiText::key("settings-sandbox-key-ready"));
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
        if self.sandbox.busy.is_some() {
            return;
        }
        let token = self.sandbox.token_input.read(cx).text().trim().to_owned();
        if token.is_empty() {
            self.sandbox.error = Some(tr("settings-sandbox-enter-token").to_string());
            cx.notify();
            return;
        }
        self.sandbox.busy = Some("settings-sandbox-connecting");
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
                        screen.sandbox.show_token_input = false;
                        screen.sandbox.notice =
                            Some(UiText::key("settings-sandbox-provider-connected"));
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
        if self.sandbox.busy.is_some() {
            return;
        }
        self.sandbox.busy = Some("settings-sandbox-testing");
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
                        screen.sandbox.show_setup_key = false;
                        screen.sandbox.notice =
                            Some(UiText::key("settings-sandbox-connection-verified"));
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
        if self.sandbox.busy.is_some() {
            return;
        }
        self.sandbox.busy = Some("settings-sandbox-disconnecting");
        self.sandbox.confirm_disconnect = None;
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
                        screen.sandbox.show_setup_key = false;
                        screen.sandbox.notice =
                            Some(UiText::key("settings-sandbox-provider-disconnected"));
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
        if self.sandbox.busy.is_some() {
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
        self.sandbox.busy = Some("settings-sandbox-creating");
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
                        screen.sandbox.notice = Some(UiText::message(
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
        if self.sandbox.busy.is_some() {
            return;
        }
        self.sandbox.busy = Some(match action {
            SandboxAction::Pause => "settings-sandbox-pausing",
            SandboxAction::Resume => "settings-sandbox-resuming",
            SandboxAction::Restart => "settings-sandbox-restarting",
            SandboxAction::Upgrade => "settings-sandbox-upgrading",
            SandboxAction::Reauthorize => "settings-sandbox-reauthorizing",
            SandboxAction::Delete => "settings-sandbox-deleting",
        });
        self.sandbox.active_resource_key = Some(resource_key.clone());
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
                screen.sandbox.active_resource_key = None;
                match result {
                    Ok(outcome) => {
                        screen.sandbox.notice = Some(UiText::key(match outcome.action {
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

    pub(super) fn render_cloud_sandboxes(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let exe_status = self
            .sandbox
            .providers
            .iter()
            .find(|p| p.provider_kind == SandboxProviderKind::ExeDev);
        let connected = exe_status.is_some_and(|p| p.connected);
        let busy = self.sandbox.busy;

        div()
            .id("cloud-sandboxes-section")
            .debug_selector(|| "cloud-sandboxes-section".to_owned())
            .flex()
            .flex_col()
            .gap_3()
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
                    .when(connected, |row| {
                        row.child(
                            widgets::ghost_button("sandbox-refresh")
                                .debug_selector(|| "sandbox-refresh".to_owned())
                                .aria_label(tr("settings-sandbox-refresh"))
                                .child(tr("settings-sandbox-refresh"))
                                .on_click(cx.listener(|screen, _, _, cx| {
                                    screen.refresh_sandboxes(cx);
                                })),
                        )
                    }),
            )
            .when_some(busy, |view, key| {
                view.child(
                    div()
                        .text_sm()
                        .text_color(gpui::rgb(theme::text_muted()))
                        .child(tr(key)),
                )
            })
            .when_some(self.sandbox.error.as_ref(), |view, error| {
                view.child(
                    widgets::card_row()
                        .border_color(gpui::rgb(theme::status_error()))
                        .child(error.clone()),
                )
            })
            .when_some(self.sandbox.notice.as_ref(), |view, notice| {
                view.child(widgets::card_row().child(notice.to_string()))
            })
            .child(self.render_exe_provider_card(exe_status, cx))
            .when(connected, |view| {
                view.child(self.render_create_sandbox_card(cx))
            })
            .children(
                self.sandbox
                    .computers
                    .iter()
                    .map(|computer| self.render_sandbox_computer_card(computer, cx)),
            )
    }

    fn render_exe_provider_card(
        &self,
        status: Option<&SandboxProviderStatus>,
        cx: &mut Context<Self>,
    ) -> Div {
        let connected = status.is_some_and(|s| s.connected);
        let setup_key = status.and_then(|s| s.setup_public_key.as_deref());
        let setup_url = status
            .and_then(|s| s.setup_url.as_deref())
            .unwrap_or("https://exe.dev/settings");
        let auth_mode = status.and_then(|s| s.auth_mode.as_deref());
        let confirming_disconnect =
            self.sandbox.confirm_disconnect == Some(SandboxProviderKind::ExeDev);

        let status_badge = if connected {
            widgets::status_badge(tr("settings-sandbox-connected"), theme::status_success())
        } else {
            widgets::status_badge(tr("settings-sandbox-not-connected"), theme::text_muted())
        };

        let subtitle = if connected {
            match auth_mode {
                Some("exe0_key") => tr("settings-sandbox-exe-auth-key"),
                Some("exe1_token") => tr("settings-sandbox-exe-auth-token"),
                _ => tr("settings-sandbox-exe-subtitle"),
            }
        } else {
            tr("settings-sandbox-exe-subtitle")
        };

        widgets::card_row()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        div()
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
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .child("exe.dev"),
                                    )
                                    .child(widgets::status_badge(
                                        tr("settings-sandbox-tier-standard-cloud"),
                                        theme::text_muted(),
                                    ))
                                    .child(status_badge),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(gpui::rgb(theme::text_muted()))
                                    .child(subtitle),
                            ),
                    )
                    .child(self.render_exe_provider_actions(
                        connected,
                        setup_key.is_some(),
                        confirming_disconnect,
                        cx,
                    )),
            )
            .when(
                setup_key.is_some() && (!connected || self.sandbox.show_setup_key),
                |card| {
                    let key_str = setup_key.unwrap_or_default().to_owned();
                    let key_for_copy = key_str.clone();
                    let url_for_open = setup_url.to_owned();
                    card.child(
                        div()
                            .p_3()
                            .border_1()
                            .border_color(gpui::rgb(theme::border()))
                            .rounded(theme::RADIUS_MD)
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(gpui::rgb(theme::text_muted()))
                                    .child(tr("settings-sandbox-exe-key-instructions")),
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
                                                screen.sandbox.notice = Some(UiText::key(
                                                    "settings-sandbox-key-copied",
                                                ));
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        widgets::ghost_button("sandbox-open-exe-settings")
                                            .debug_selector(|| {
                                                "sandbox-open-exe-settings".to_owned()
                                            })
                                            .aria_label(tr("settings-sandbox-open-exe-security"))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .child(tr("settings-sandbox-open-exe-security"))
                                                    .child(widgets::external_mark(
                                                        theme::text_muted(),
                                                    )),
                                            )
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.open_url(&url_for_open);
                                            })),
                                    )
                                    .child(
                                        widgets::default_button("sandbox-verify-exe-key")
                                            .debug_selector(|| "sandbox-verify-exe-key".to_owned())
                                            .aria_label(tr("settings-sandbox-test-connection"))
                                            .child(tr("settings-sandbox-test-connection"))
                                            .on_click(cx.listener(|screen, _, _, cx| {
                                                screen.sandbox_verify_provider(
                                                    SandboxProviderKind::ExeDev,
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    )
                },
            )
            .when(self.sandbox.show_token_input, |card| {
                card.child(
                    div()
                        .p_3()
                        .border_1()
                        .border_color(gpui::rgb(theme::border()))
                        .rounded(theme::RADIUS_MD)
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(gpui::rgb(theme::text_muted()))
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
                                .child(
                                    widgets::default_button("sandbox-save-exe-token")
                                        .debug_selector(|| "sandbox-save-exe-token".to_owned())
                                        .aria_label(tr("settings-sandbox-connect-token"))
                                        .child(tr("settings-sandbox-connect-token"))
                                        .on_click(cx.listener(|screen, _, _, cx| {
                                            screen.sandbox_save_exe_token(cx);
                                        })),
                                )
                                .child(
                                    widgets::ghost_button("sandbox-cancel-exe-token")
                                        .aria_label(tr("settings-remote-cancel"))
                                        .child(tr("settings-remote-cancel"))
                                        .on_click(cx.listener(|screen, _, _, cx| {
                                            screen.sandbox.show_token_input = false;
                                            screen.sandbox.token_input.update(cx, |i, cx| {
                                                i.clear(cx);
                                            });
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
    }

    fn render_exe_provider_actions(
        &self,
        connected: bool,
        has_setup_key: bool,
        confirming_disconnect: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        if confirming_disconnect {
            return div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    widgets::danger_button("sandbox-confirm-disconnect-exe")
                        .debug_selector(|| "sandbox-confirm-disconnect-exe".to_owned())
                        .aria_label(tr("settings-sandbox-confirm-disconnect"))
                        .child(tr("settings-sandbox-confirm-disconnect"))
                        .on_click(cx.listener(|screen, _, _, cx| {
                            screen.sandbox_disconnect_provider(SandboxProviderKind::ExeDev, cx);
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
                );
        }

        if connected {
            let show_key = self.sandbox.show_setup_key;
            return div()
                .flex()
                .items_center()
                .gap_2()
                .flex_wrap()
                .child(
                    widgets::secondary_button("sandbox-test-exe")
                        .debug_selector(|| "sandbox-test-exe".to_owned())
                        .aria_label(tr("settings-sandbox-test-connection"))
                        .child(tr("settings-sandbox-test-connection"))
                        .on_click(cx.listener(|screen, _, _, cx| {
                            screen.sandbox_verify_provider(SandboxProviderKind::ExeDev, cx);
                        })),
                )
                .when(has_setup_key, |row| {
                    row.child(
                        widgets::ghost_button("sandbox-toggle-exe-key")
                            .aria_label(tr(if show_key {
                                "settings-sandbox-hide-key"
                            } else {
                                "settings-sandbox-show-key"
                            }))
                            .child(tr(if show_key {
                                "settings-sandbox-hide-key"
                            } else {
                                "settings-sandbox-show-key"
                            }))
                            .on_click(cx.listener(move |screen, _, _, cx| {
                                screen.sandbox.show_setup_key = !show_key;
                                cx.notify();
                            })),
                    )
                })
                .child(
                    widgets::ghost_button("sandbox-disconnect-exe")
                        .debug_selector(|| "sandbox-disconnect-exe".to_owned())
                        .aria_label(tr("settings-sandbox-disconnect"))
                        .child(tr("settings-sandbox-disconnect"))
                        .on_click(cx.listener(|screen, _, _, cx| {
                            screen.sandbox.confirm_disconnect = Some(SandboxProviderKind::ExeDev);
                            cx.notify();
                        })),
                );
        }

        div()
            .flex()
            .items_center()
            .gap_2()
            .flex_wrap()
            .child(
                widgets::default_button("sandbox-generate-exe-key")
                    .debug_selector(|| "sandbox-generate-exe-key".to_owned())
                    .aria_label(tr("settings-sandbox-generate-key"))
                    .child(tr("settings-sandbox-generate-key"))
                    .on_click(cx.listener(|screen, _, _, cx| {
                        screen.sandbox_init_exe_key(false, cx);
                    })),
            )
            .child(
                widgets::ghost_button("sandbox-use-exe-token")
                    .debug_selector(|| "sandbox-use-exe-token".to_owned())
                    .aria_label(tr("settings-sandbox-use-token"))
                    .child(tr("settings-sandbox-use-token"))
                    .on_click(cx.listener(|screen, _, _, cx| {
                        screen.sandbox.show_token_input = !screen.sandbox.show_token_input;
                        cx.notify();
                    })),
            )
    }

    fn render_create_sandbox_card(&self, cx: &mut Context<Self>) -> Div {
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
                    ),
            )
    }

    fn render_sandbox_computer_card(
        &self,
        computer: &SandboxComputerView,
        cx: &mut Context<Self>,
    ) -> Div {
        let resource_key = computer.resource_key.clone();
        let provider_kind = computer.provider_kind;
        let confirming_delete = self.sandbox.confirm_delete.as_deref() == Some(&resource_key);
        let is_paired = computer
            .linked_endpoint_id
            .as_deref()
            .is_some_and(|ep| self.can_connect(ep));

        let (power_label, power_color) = match computer.power_state {
            ProviderPowerState::Running => (
                tr("settings-sandbox-power-running"),
                theme::status_success(),
            ),
            ProviderPowerState::Paused => {
                (tr("settings-sandbox-power-paused"), theme::text_muted())
            }
            ProviderPowerState::Provisioning => {
                (tr("settings-sandbox-power-provisioning"), theme::accent())
            }
            ProviderPowerState::Stopped => {
                (tr("settings-sandbox-power-stopped"), theme::text_muted())
            }
            ProviderPowerState::WaitingForUnlock => {
                (tr("settings-sandbox-power-locked"), theme::status_warning())
            }
            ProviderPowerState::Error => {
                (tr("settings-sandbox-power-error"), theme::status_error())
            }
            ProviderPowerState::Unknown => {
                (tr("settings-sandbox-power-unknown"), theme::text_muted())
            }
        };

        let (work_label, work_color) = if computer.reauthorize_needed {
            (
                tr("settings-sandbox-work-reauthorize-needed"),
                theme::status_warning(),
            )
        } else if is_paired {
            (tr("settings-sandbox-work-paired"), theme::status_success())
        } else if computer.linked_endpoint_id.is_some() {
            (tr("settings-sandbox-work-not-paired"), theme::text_muted())
        } else {
            (
                tr("settings-sandbox-work-setup-incomplete"),
                theme::status_warning(),
            )
        };

        let tier_label = match computer.capabilities.privacy_tier {
            PrivacyTier::StandardCloud => tr("settings-sandbox-tier-standard-cloud"),
            PrivacyTier::ConfidentialTee => tr("settings-sandbox-tier-confidential-tee"),
        };

        let meta_line = match computer
            .region_display
            .as_deref()
            .or(computer.region.as_deref())
        {
            Some(region) => tr_args(
                "settings-sandbox-meta-with-region",
                [
                    ("vm", computer.vm_name.clone().into()),
                    ("region", region.to_owned().into()),
                ],
            )
            .to_string(),
            None => computer.vm_name.clone(),
        };

        let needs_auth = computer.reauthorize_needed || computer.linked_endpoint_id.is_none();
        let is_paused = matches!(
            computer.power_state,
            ProviderPowerState::Paused | ProviderPowerState::Stopped
        );

        widgets::card_row()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        div()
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
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .child(computer.display_name.clone()),
                                    )
                                    .child(widgets::status_badge(tier_label, theme::text_muted()))
                                    .child(widgets::status_badge(power_label, power_color))
                                    .child(widgets::status_badge(work_label, work_color)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(gpui::rgb(theme::text_muted()))
                                    .child(meta_line),
                            ),
                    ),
            )
            .child(if confirming_delete {
                let delete_key = resource_key.clone();
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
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
                                widgets::danger_button(format!(
                                    "sandbox-confirm-delete-{resource_key}"
                                ))
                                .aria_label(tr("settings-sandbox-confirm-delete"))
                                .child(tr("settings-sandbox-confirm-delete"))
                                .on_click(cx.listener(
                                    move |screen, _, _, cx| {
                                        screen.sandbox_run_action(
                                            provider_kind,
                                            delete_key.clone(),
                                            SandboxAction::Delete,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                widgets::ghost_button(format!(
                                    "sandbox-cancel-delete-{resource_key}"
                                ))
                                .aria_label(tr("settings-remote-cancel"))
                                .child(tr("settings-remote-cancel"))
                                .on_click(cx.listener(
                                    |screen, _, _, cx| {
                                        screen.sandbox.confirm_delete = None;
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
            } else {
                let reauth_key = resource_key.clone();
                let power_key = resource_key.clone();
                let restart_key = resource_key.clone();
                let upgrade_key = resource_key.clone();
                let delete_prompt_key = resource_key.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .when(needs_auth, |row| {
                        row.child(
                            widgets::default_button(format!("sandbox-reauth-{resource_key}"))
                                .aria_label(tr("settings-sandbox-reauthorize"))
                                .child(tr("settings-sandbox-reauthorize"))
                                .on_click(cx.listener(move |screen, _, _, cx| {
                                    screen.sandbox_run_action(
                                        provider_kind,
                                        reauth_key.clone(),
                                        SandboxAction::Reauthorize,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(computer.capabilities.supports_pause, |row| {
                        let action = if is_paused {
                            SandboxAction::Resume
                        } else {
                            SandboxAction::Pause
                        };
                        let label = if is_paused {
                            tr("settings-sandbox-resume")
                        } else {
                            tr("settings-sandbox-pause")
                        };
                        row.child(
                            widgets::secondary_button(format!("sandbox-power-{resource_key}"))
                                .aria_label(label.clone())
                                .child(label)
                                .on_click(cx.listener(move |screen, _, _, cx| {
                                    screen.sandbox_run_action(
                                        provider_kind,
                                        power_key.clone(),
                                        action,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(computer.capabilities.supports_restart, |row| {
                        row.child(
                            widgets::secondary_button(format!("sandbox-restart-{resource_key}"))
                                .aria_label(tr("settings-sandbox-restart"))
                                .child(tr("settings-sandbox-restart"))
                                .on_click(cx.listener(move |screen, _, _, cx| {
                                    screen.sandbox_run_action(
                                        provider_kind,
                                        restart_key.clone(),
                                        SandboxAction::Restart,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(computer.capabilities.supports_upgrade, |row| {
                        row.child(
                            widgets::ghost_button(format!("sandbox-upgrade-{resource_key}"))
                                .aria_label(tr("settings-sandbox-upgrade"))
                                .child(tr("settings-sandbox-upgrade"))
                                .on_click(cx.listener(move |screen, _, _, cx| {
                                    screen.sandbox_run_action(
                                        provider_kind,
                                        upgrade_key.clone(),
                                        SandboxAction::Upgrade,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .child(
                        widgets::danger_outline_button(format!("sandbox-delete-{resource_key}"))
                            .aria_label(tr("settings-sandbox-delete"))
                            .child(tr("settings-sandbox-delete"))
                            .on_click(cx.listener(move |screen, _, _, cx| {
                                screen.sandbox.confirm_delete = Some(delete_prompt_key.clone());
                                cx.notify();
                            })),
                    )
            })
    }
}
