//! About > Diagnostics: reveal the local diagnostic log file or copy a
//! support summary without account or conversation data.

use std::time::Duration;

use gpui::{Context, Div, div, prelude::*};

use super::navigation::{AboutTarget, SettingsTarget};
use super::{SettingsScreen, theme, widgets};
use crate::diagnostics::{DiagnosticInfo, reveal_log_target, support_details_report};
use crate::ui::i18n::{UiText, tr};

const COPY_DETAILS_TAB_INDEX: isize = 10;
const SHOW_LOG_TAB_INDEX: isize = 11;
const COPIED_RESET_DELAY: Duration = Duration::from_millis(1400);

pub(super) struct DiagnosticsState {
    pub(super) info: DiagnosticInfo,
    pub(super) details_copied: bool,
    copy_generation: u64,
    pub(super) revealing: bool,
    pub(super) notice: Option<UiText>,
}

impl Default for DiagnosticsState {
    fn default() -> Self {
        Self {
            info: DiagnosticInfo::for_current_profile(),
            details_copied: false,
            copy_generation: 0,
            revealing: false,
            notice: None,
        }
    }
}

impl SettingsScreen {
    pub(super) fn copy_diagnostic_details(&mut self, cx: &mut Context<Self>) {
        let report = support_details_report(&self.diagnostics.info, None);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(report));
        self.diagnostics.copy_generation = self.diagnostics.copy_generation.wrapping_add(1);
        let generation = self.diagnostics.copy_generation;
        self.diagnostics.details_copied = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_RESET_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if this.diagnostics.copy_generation == generation {
                    this.diagnostics.details_copied = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn show_diagnostic_log(&mut self, cx: &mut Context<Self>) {
        if self.diagnostics.revealing {
            return;
        }
        let log_file = self.diagnostics.info.log_file.clone();
        self.diagnostics.revealing = true;
        self.diagnostics.notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let target = cx
                .background_executor()
                .spawn(async move { reveal_log_target(&log_file) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.diagnostics.revealing = false;
                if let Some(path) = target {
                    cx.reveal_path(&path);
                } else {
                    this.diagnostics.notice = Some(UiText::key("settings-diagnostics-log-missing"));
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_diagnostics_card(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.diagnostics;
        let copy_label = tr(if state.details_copied {
            "common-copied"
        } else {
            "settings-diagnostics-copy-details"
        });
        let show_label = tr("settings-diagnostics-show-log");
        let row = widgets::card_row().flex().flex_col().gap_3().child(
            div()
                .flex()
                .items_start()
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
                                .child(gpui::text!(tr("settings-diagnostics-log"))),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(gpui::rgb(theme::text_muted()))
                                .child(gpui::text!(tr("settings-diagnostics-log-description"))),
                        )
                        .child(
                            div()
                                .pt_1()
                                .text_xs()
                                .font_family(crate::assets::FONT_MONO)
                                .text_color(gpui::rgb(theme::text_secondary()))
                                .child(gpui::text!(state.info.log_display.clone())),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .child(
                            self.application_target(
                                || SettingsTarget::About(AboutTarget::CopyDetails),
                                widgets::ghost_button("settings-diagnostics-copy-details")
                                    .py_1p5()
                                    .flex_shrink_0()
                                    .tab_index(COPY_DETAILS_TAB_INDEX)
                                    .aria_label(copy_label.clone())
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.copy_diagnostic_details(cx);
                                    }))
                                    .on_key_down(Self::on_press_key(
                                        Self::copy_diagnostic_details,
                                        cx,
                                    ))
                                    .child(gpui::text!(copy_label)),
                            ),
                        )
                        .child(
                            self.application_target(
                                || SettingsTarget::About(AboutTarget::ShowLog),
                                widgets::secondary_button("settings-diagnostics-show-log")
                                    .py_1p5()
                                    .flex_shrink_0()
                                    .aria_label(show_label.clone())
                                    .when(state.revealing, |button| button.opacity(0.6))
                                    .when(!state.revealing, |button| {
                                        button
                                            .tab_index(SHOW_LOG_TAB_INDEX)
                                            .on_click(cx.listener(|this, _event, _window, cx| {
                                                this.show_diagnostic_log(cx);
                                            }))
                                            .on_key_down(Self::on_press_key(
                                                Self::show_diagnostic_log,
                                                cx,
                                            ))
                                    })
                                    .child(gpui::text!(show_label)),
                            ),
                        ),
                ),
        );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(row)
            .when_some(state.notice.clone(), |section, notice| {
                section.child(widgets::banner(widgets::Tone::Error, notice))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::settings::Section;
    use gpui::{AppContext, TestAppContext};
    use std::path::PathBuf;

    fn about_settings(cx: &mut TestAppContext) -> gpui::Entity<SettingsScreen> {
        cx.executor().allow_parking();
        let backend = std::sync::Arc::new(
            crate::backend::AgentBackend::for_test("http://127.0.0.1:9".to_string(), String::new())
                .expect("backend"),
        );
        cx.new(|cx| {
            SettingsScreen::new(
                backend.clone(),
                backend,
                "user".to_string(),
                crate::settings::AppSettings::default(),
                crate::shortcuts::ShortcutSnapshot {
                    generation: 1,
                    rows: Vec::new(),
                    last_error: None,
                    compatibility_warning: None,
                },
                Section::About,
                cx,
            )
        })
    }

    #[gpui::test]
    fn about_search_keywords_match_log_and_diagnostics(cx: &mut TestAppContext) {
        let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
        let settings = about_settings(cx);
        for query in ["log", "logs", "diagnostics", "support"] {
            settings.update(cx, |this, _| {
                this.sidebar_query = query.to_string();
                this.rebuild_sidebar_sections();
                assert!(
                    this.visible_sections().contains(&Section::About),
                    "query `{query}` should match Section::About"
                );
            });
        }
    }

    #[test]
    fn diagnostics_state_formats_home_relative_log_path() {
        let state = DiagnosticsState {
            info: DiagnosticInfo::with_path(
                PathBuf::from(
                    "/Users/alice/Library/Application Support/maple-agent-prod/store-v1/logs/maple-agent.log",
                ),
                Some(std::path::Path::new("/Users/alice")),
                true,
            ),
            ..DiagnosticsState::default()
        };
        let report = support_details_report(&state.info, None);
        assert!(!report.contains("alice"));
        assert!(report.contains("maple-agent.log"));
    }

    #[gpui::test]
    fn about_diagnostics_copies_support_details_and_resets_feedback(cx: &mut TestAppContext) {
        let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
        let settings = about_settings(cx);
        settings.update(cx, |this, cx| {
            this.diagnostics.info.log_display = "~/fixture/logs/maple-agent.log".into();
            this.copy_diagnostic_details(cx);
            assert!(this.diagnostics.details_copied);
        });
        let report = cx.read_from_clipboard().unwrap().text().unwrap();
        let lines: Vec<_> = report.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with(crate::profile::DISPLAY_NAME));
        assert!(lines[0].contains(env!("CARGO_PKG_VERSION")));
        assert_eq!(lines[1], crate::system_info::os_description());
        assert_eq!(lines[2], "Log file: ~/fixture/logs/maple-agent.log");

        cx.background_executor.advance_clock(COPIED_RESET_DELAY);
        cx.run_until_parked();
        settings.read_with(cx, |this, _| {
            assert!(!this.diagnostics.details_copied);
        });
    }

    #[gpui::test]
    fn about_diagnostics_missing_log_shows_inline_notice(cx: &mut TestAppContext) {
        let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing/logs/maple-agent.log");
        let settings = about_settings(cx);
        settings.update(cx, |this, cx| {
            this.diagnostics.info.log_file = missing;
            this.show_diagnostic_log(cx);
            assert!(this.diagnostics.revealing);
        });
        cx.run_until_parked();
        settings.read_with(cx, |this, _| {
            assert!(!this.diagnostics.revealing);
            assert_eq!(
                this.diagnostics.notice,
                Some(UiText::key("settings-diagnostics-log-missing"))
            );
        });
    }

    #[gpui::test]
    fn about_section_exposes_application_vim_diagnostic_targets(cx: &mut TestAppContext) {
        let settings = about_settings(cx);
        settings.read_with(cx, |this, _| {
            assert_eq!(
                this.visible_application_targets(),
                vec![
                    SettingsTarget::About(AboutTarget::CopyDetails),
                    SettingsTarget::About(AboutTarget::ShowLog),
                ]
            );
        });
    }
}
