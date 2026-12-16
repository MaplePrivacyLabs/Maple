//! General > Command line: install the `maple-agent` launcher so terminals
//! and ACP clients can start this app. File work lives in
//! [`crate::cli_launcher`]; this is its row and button.

use gpui::{Context, Div, SharedString, div, prelude::*};

use super::navigation::{GeneralTarget, SettingsTarget};
use super::{SettingsScreen, theme, widgets};
use crate::cli_launcher::{LauncherError, LauncherState, LauncherStatus, UnavailableReason};
use crate::ui::i18n::{MessageCache, tr};

const ACTION_TAB_INDEX: isize = 10;

#[derive(Default)]
pub(super) struct CommandLineState {
    /// None until the first check finishes.
    status: Option<LauncherStatus>,
    busy: bool,
    error: Option<LauncherError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CommandLineAction {
    Install,
    Update,
    Remove,
}

impl CommandLineAction {
    fn label(self, busy: bool) -> SharedString {
        tr(match (self, busy) {
            (Self::Install, false) => "settings-command-line-install",
            (Self::Install, true) => "settings-command-line-installing",
            (Self::Update, false) => "settings-command-line-update",
            (Self::Update, true) => "settings-command-line-updating",
            (Self::Remove, false) => "settings-command-line-remove",
            (Self::Remove, true) => "settings-command-line-removing",
        })
    }
}

fn unavailable_description(reason: UnavailableReason) -> SharedString {
    tr(match reason {
        UnavailableReason::Unpackaged => "settings-command-line-unavailable-unpackaged",
        UnavailableReason::NoHomeDir => "settings-command-line-unavailable-no-home",
        UnavailableReason::LocateApp => "settings-command-line-unavailable-locate-app",
        UnavailableReason::MacosTemporaryLocation => {
            "settings-command-line-unavailable-macos-location"
        }
        UnavailableReason::Flatpak => "settings-command-line-unavailable-flatpak",
        UnavailableReason::Windows => "settings-command-line-unavailable-windows",
        UnavailableReason::UnsupportedPlatform => "settings-command-line-unavailable-platform",
        UnavailableReason::CheckFailed => "settings-command-line-unavailable-check-failed",
        UnavailableReason::NonUtf8InstallPath => "settings-command-line-unavailable-non-utf8",
    })
}

fn error_description(error: &LauncherError, messages: &MessageCache) -> SharedString {
    match error {
        LauncherError::Unavailable(reason) => unavailable_description(*reason),
        LauncherError::Cancelled => tr("settings-command-line-error-cancelled"),
        LauncherError::AdminPromptFailed => tr("settings-command-line-error-admin-prompt"),
        LauncherError::AdminChangeFailed => tr("settings-command-line-error-admin-change"),
        LauncherError::AdminUnavailable => tr("settings-command-line-error-admin-unavailable"),
        LauncherError::UnsafeDirectory { dir } => messages.get(
            "settings-command-line-error-unsafe-dir",
            [("dir", dir.clone().into())],
        ),
        LauncherError::Foreign { path } => messages.get(
            "settings-command-line-error-foreign",
            [("path", path.clone().into())],
        ),
        LauncherError::WriteFailed { path, detail } => messages.get(
            "settings-command-line-error-write",
            [
                ("path", path.clone().into()),
                ("detail", detail.clone().into()),
            ],
        ),
        LauncherError::RemoveFailed { path, detail } => messages.get(
            "settings-command-line-error-remove",
            [
                ("path", path.clone().into()),
                ("detail", detail.clone().into()),
            ],
        ),
        LauncherError::InvalidPath => tr("settings-command-line-error-invalid-path"),
        LauncherError::TaskFailed => tr("settings-command-line-error-task-failed"),
    }
}

fn description(status: Option<&LauncherStatus>, messages: &MessageCache) -> SharedString {
    let Some(status) = status else {
        return tr("settings-command-line-checking");
    };
    let command = status.command;
    match status.state {
        LauncherState::Unavailable(reason) => unavailable_description(reason),
        LauncherState::Missing => messages.get(
            "settings-command-line-missing",
            [
                ("command", command.into()),
                ("dir", status.display_dir.clone().into()),
            ],
        ),
        LauncherState::Installed | LauncherState::InstalledByInstaller
            if status.on_path == Some(false) =>
        {
            messages.get(
                "settings-command-line-installed-off-path",
                [
                    ("command", command.into()),
                    ("path", status.display_path.clone().into()),
                    ("dir", status.display_dir.clone().into()),
                ],
            )
        }
        LauncherState::Installed | LauncherState::InstalledByInstaller => messages.get(
            "settings-command-line-installed",
            [
                ("command", command.into()),
                ("path", status.display_path.clone().into()),
            ],
        ),
        LauncherState::Stale => messages.get(
            "settings-command-line-stale",
            [("path", status.display_path.clone().into())],
        ),
        LauncherState::Foreign => messages.get(
            "settings-command-line-foreign",
            [("path", status.display_path.clone().into())],
        ),
    }
}

impl SettingsScreen {
    pub(super) fn load_command_line(&self, cx: &mut Context<Self>) {
        self.call(
            async { Ok(crate::cli_launcher::load_status().await) },
            cx,
            |this, result: Result<LauncherStatus, String>, cx| {
                this.command_line.status = Some(result.unwrap_or_else(|_| {
                    LauncherStatus::unavailable(UnavailableReason::CheckFailed)
                }));
                if this.settings.application_vim_enabled {
                    this.reconcile_application_vim_target();
                }
                cx.notify();
            },
        );
    }

    /// The row's one button, if its state has something to do.
    pub(super) fn command_line_action(&self) -> Option<CommandLineAction> {
        match self.command_line.status.as_ref()?.state {
            LauncherState::Missing => Some(CommandLineAction::Install),
            LauncherState::Stale => Some(CommandLineAction::Update),
            LauncherState::Installed => Some(CommandLineAction::Remove),
            LauncherState::InstalledByInstaller
            | LauncherState::Foreign
            | LauncherState::Unavailable(_) => None,
        }
    }

    pub(super) fn run_command_line_action(&mut self, cx: &mut Context<Self>) {
        let Some(action) = self.command_line_action() else {
            return;
        };
        if self.command_line.busy {
            return;
        }
        self.command_line.busy = true;
        self.command_line.error = None;
        cx.notify();
        self.call(
            async move {
                let change = match action {
                    CommandLineAction::Install | CommandLineAction::Update => {
                        crate::cli_launcher::install().await
                    }
                    CommandLineAction::Remove => crate::cli_launcher::remove().await,
                };
                let status = crate::cli_launcher::load_status().await;
                Ok((status, change.err()))
            },
            cx,
            |this, result: Result<(LauncherStatus, Option<LauncherError>), String>, cx| {
                this.command_line.busy = false;
                match result {
                    Ok((status, error)) => {
                        this.command_line.status = Some(status);
                        if let Some(error) = error {
                            log::warn!("Command line launcher change failed");
                            this.command_line.error = Some(error);
                        }
                    }
                    Err(_) => {
                        log::warn!("Command line launcher task did not finish");
                        this.command_line.error = Some(LauncherError::TaskFailed);
                    }
                }
                if this.settings.application_vim_enabled {
                    this.reconcile_application_vim_target();
                }
                cx.notify();
            },
        );
    }

    pub(super) fn render_command_line_row(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.command_line;
        let row = widgets::card_row()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(gpui::rgb(theme::text_primary()))
                            .child(gpui::text!(tr("settings-command-line-tool"))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(gpui::rgb(theme::text_muted()))
                            .child(gpui::text!(description(
                                state.status.as_ref(),
                                &self.messages
                            ))),
                    ),
            )
            .when_some(self.command_line_action(), |row, action| {
                let label = action.label(state.busy);
                row.child(
                    self.application_target(
                        || SettingsTarget::General(GeneralTarget::CommandLine),
                        widgets::secondary_button("settings-command-line-action")
                            .py_1p5()
                            .flex_shrink_0()
                            .aria_label(label.clone())
                            .when(state.busy, |button| button.opacity(0.6))
                            .when(!state.busy, |button| {
                                button
                                    .tab_index(ACTION_TAB_INDEX)
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.run_command_line_action(cx);
                                    }))
                                    .on_key_down(Self::on_press_key(
                                        Self::run_command_line_action,
                                        cx,
                                    ))
                            })
                            .child(gpui::text!(label)),
                    ),
                )
            });
        div().flex().flex_col().gap_2().child(row).when_some(
            state.error.as_ref(),
            |column, error| {
                column.child(
                    div()
                        .text_xs()
                        .text_color(gpui::rgb(theme::status_error()))
                        .child(gpui::text!(error_description(error, &self.messages))),
                )
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::i18n::{TestLocalizationGuard, apply_preference};

    fn status(state: LauncherState, on_path: Option<bool>) -> LauncherStatus {
        LauncherStatus {
            state,
            command: "maple-agent",
            display_path: "~/.local/bin/maple-agent".to_string(),
            display_dir: "~/.local/bin".to_string(),
            on_path,
        }
    }

    #[test]
    fn the_description_says_when_the_folder_is_off_path() {
        let _locale = TestLocalizationGuard::enable();
        let messages = MessageCache::default();
        let off = description(
            Some(&status(LauncherState::Installed, Some(false))),
            &messages,
        );
        assert!(off.contains("not on your shell\u{2019}s PATH"), "{off}");
        let on = description(
            Some(&status(LauncherState::Installed, Some(true))),
            &messages,
        );
        assert!(!on.contains("PATH"), "{on}");
        let unknown = description(
            Some(&status(LauncherState::InstalledByInstaller, None)),
            &messages,
        );
        assert!(!unknown.contains("PATH"), "{unknown}");
    }

    #[test]
    fn command_line_copy_switches_locale_live() {
        let _locale = TestLocalizationGuard::enable();
        let messages = MessageCache::default();
        let current = status(LauncherState::Missing, None);
        let foreign = LauncherError::Foreign {
            path: "/usr/local/bin/maple-agent".to_string(),
        };
        let unsafe_dir = LauncherError::UnsafeDirectory {
            dir: "/usr/local/bin".to_string(),
        };
        for (locale, install_label) in [
            ("en", "Install"),
            ("es", "Instalar"),
            ("de", "Installieren"),
            ("ko", "설치"),
        ] {
            apply_preference(Some(locale));
            assert_eq!(
                CommandLineAction::Install.label(false).as_ref(),
                install_label
            );
            let text = description(Some(&current), &messages);
            assert!(text.contains("maple-agent"), "{locale}: {text}");
            let error = error_description(&foreign, &messages);
            assert!(
                error.contains("/usr/local/bin/maple-agent"),
                "{locale}: {error}"
            );
            let dir_error = error_description(&unsafe_dir, &messages);
            assert!(
                dir_error.contains("/usr/local/bin"),
                "{locale}: {dir_error}"
            );
        }
    }
}
