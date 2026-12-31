//! General settings presentation; persisted values and element IDs stay stable.
use super::*;
use crate::ui::i18n::tr;
use crate::ui::theme::{ActiveTheme as _, Mode, Preference};
use gpui::BoxShadow;

impl SettingsScreen {
    pub(super) fn system_dictation_label() -> String {
        let language = crate::audio::local::catalog::selected(None);
        crate::ui::i18n::tr_args(
            "settings-language-system",
            [("language", language.name.into())],
        )
        .to_string()
    }

    pub(super) fn choose_dictation_language(&mut self, index: usize, cx: &mut Context<Self>) {
        use crate::audio::local::{self, catalog};
        let language = if index == 0 {
            catalog::selected(None)
        } else if let Some(language) = catalog::LANGUAGES.get(index - 1) {
            *language
        } else {
            return;
        };
        let code = (index != 0).then(|| language.code.to_owned());
        if self.dictation_setup.as_ref().is_some_and(|setup| {
            setup.code == code && *setup.status.read(cx) != "chat-dictation-failed"
        }) {
            return;
        }
        let (cancel, rx) = tokio::sync::oneshot::channel();
        let worker = self.backend.spawn(local::install(language, rx));
        self.start_dictation_setup(
            code,
            async move {
                let result = worker.await;
                drop(cancel);
                matches!(result, Ok(Ok(())))
            },
            cx,
        );
    }

    pub(super) fn start_dictation_setup(
        &mut self,
        code: Option<String>,
        ready: impl Future<Output = bool> + 'static,
        cx: &mut Context<Self>,
    ) {
        // Each choice owns a distinct status. Dropping its task closes the
        // cancellation channel and late results cannot change another choice.
        let status = cx.new(|_| "chat-dictation-loading");
        let task = status.update(cx, |_, cx| {
            cx.spawn(async move |status, cx| {
                let key = if ready.await {
                    "settings-dictation-ready"
                } else {
                    "chat-dictation-failed"
                };
                status
                    .update(cx, |value, cx| {
                        *value = key;
                        cx.notify();
                    })
                    .ok();
            })
        });
        self.attach_dictation_setup(
            Some(DictationSetup {
                status,
                code,
                _task: task,
            }),
            cx,
        );
    }

    pub(crate) fn attach_dictation_setup(
        &mut self,
        setup: Option<DictationSetup>,
        cx: &mut Context<Self>,
    ) {
        if let Some(setup) = &setup {
            cx.observe(&setup.status, |this, status, cx| {
                if let Some(active) = &this.dictation_setup
                    && active.status == status
                    && *status.read(cx) == "settings-dictation-ready"
                    && this.settings.dictation_language != active.code
                {
                    let code = active.code.clone();
                    this.edit_setting(move |s| s.dictation_language = code, cx);
                }
                cx.notify();
            })
            .detach();
        }
        self.dictation_setup = setup;
        cx.notify();
    }

    pub(super) fn dictation_description(&self, cx: &gpui::App) -> &'static str {
        self.dictation_setup
            .as_ref()
            .map_or("settings-dictation-description", |setup| {
                *setup.status.read(cx)
            })
    }

    pub(super) fn render_general(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let defaults_rows = vec![
            self.application_target(
                || SettingsTarget::General(GeneralTarget::Language),
                self.setting_menu_row(
                    &crate::ui::i18n::tr("settings-language"),
                    &crate::ui::i18n::tr("settings-language-description"),
                    SettingMenu::Language,
                    window,
                    cx,
                )
                .into_any_element(),
            ),
            self.application_target(
                || SettingsTarget::General(GeneralTarget::SteerActiveRunMessages),
                localized_toggle_row(
                    "steer-active-run-messages",
                    &tr("settings-steer-active-run-messages"),
                    &tr("settings-steer-active-run-messages-description"),
                    self.settings.steer_active_run_messages,
                    cx.listener(|this, _event, _window, cx| {
                        this.toggle_steer_active_run_messages(cx);
                    }),
                ),
            ),
        ];
        let notifications_rows = vec![
            self.application_target(
                || SettingsTarget::General(GeneralTarget::Notifications),
                localized_toggle_row(
                    "desktop-notifications",
                    &tr("settings-notifications"),
                    &tr("settings-notifications-description"),
                    self.settings.desktop_notifications,
                    cx.listener(|this, _event, _window, cx| {
                        this.toggle_desktop_notifications(cx);
                    }),
                ),
            ),
            self.application_target(
                || SettingsTarget::General(GeneralTarget::PasswordNotificationDetails),
                localized_toggle_row(
                    "show-task-details-in-password-mode",
                    &tr("settings-password-details"),
                    &tr("settings-password-details-description"),
                    self.settings.password_notification_details,
                    cx.listener(|this, _event, _window, cx| {
                        this.toggle_password_notification_details(cx);
                    }),
                ),
            ),
        ];
        let editing_rows = vec![
            self.application_target(
                || SettingsTarget::General(GeneralTarget::ComposerVim),
                localized_toggle_row(
                    "vim-mode-in-composer",
                    &tr("settings-composer-vim"),
                    &tr("settings-composer-vim-description"),
                    self.settings.composer_vim_enabled,
                    cx.listener(|this, _event, _window, cx| {
                        this.toggle_composer_vim(cx);
                    }),
                ),
            ),
            self.application_target(
                || SettingsTarget::General(GeneralTarget::ApplicationVim),
                localized_toggle_row(
                    "vim-navigation-across-the-app",
                    &tr("settings-application-vim"),
                    &tr("settings-application-vim-description"),
                    self.settings.application_vim_enabled,
                    cx.listener(|this, _event, _window, cx| {
                        this.toggle_application_vim(cx);
                    }),
                ),
            ),
        ];
        let mut voice_rows = vec![
            self.application_target(
                || SettingsTarget::General(GeneralTarget::DictationLanguage),
                self.setting_menu_row(
                    &tr("settings-dictation-language"),
                    &tr(self.dictation_description(cx)),
                    SettingMenu::DictationLanguage,
                    window,
                    cx,
                )
                .into_any_element(),
            ),
            self.application_target(
                || SettingsTarget::General(GeneralTarget::Voice),
                self.setting_menu_row(
                    &tr("settings-speech-voice"),
                    &tr("settings-speech-voice-description"),
                    SettingMenu::Voice,
                    window,
                    cx,
                )
                .into_any_element(),
            ),
            self.application_target(
                || SettingsTarget::General(GeneralTarget::SpeechSpeed),
                self.setting_menu_row(
                    &tr("settings-speech-speed"),
                    &tr("settings-speech-speed-description"),
                    SettingMenu::SpeechSpeed,
                    window,
                    cx,
                )
                .into_any_element(),
            ),
        ];
        if let Some(row) = self
            .shortcut_snapshot
            .rows
            .iter()
            .find(|row| row.slot_id == "chat.dictation")
        {
            let mut shortcut = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(self.render_shortcut_row(row, cx));
            if let Some(recorder) = &self.shortcut_recorder {
                shortcut = shortcut.child(self.render_shortcut_recorder(recorder, cx));
            }
            if let Some((tone, notice)) = &self.shortcut_notice {
                shortcut = shortcut.child(widgets::banner(*tone, notice.clone()));
            }
            voice_rows.insert(1, shortcut.into_any_element());
        }
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(page_header(
                &tr("settings-section-general"),
                &tr("settings-general-subtitle"),
            ))
            .child(subsection_title(&tr("settings-defaults")))
            .child(widgets::card_stack(defaults_rows))
            .child(subsection_title(&tr("settings-notifications-heading")))
            .child(widgets::card_stack(notifications_rows))
            .child(subsection_title(&tr("settings-editing")))
            .child(widgets::card_stack(editing_rows))
            .child(subsection_title(&tr("settings-voice")))
            .child(widgets::card_stack(voice_rows))
            .child(subsection_title(&tr("settings-agent-instructions")))
            .child(self.render_prompt_editor_card(cx))
            .child(subsection_title(&tr("settings-command-line")))
            .child(self.render_command_line_row(cx))
    }

    pub(super) fn render_appearance(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let theme_rows = vec![
            self.mode_selector_row(cx).into_any_element(),
            self.theme_selector_row(cx).into_any_element(),
            self.application_target(
                || SettingsTarget::Appearance(AppearanceTarget::ReduceMotion),
                localized_toggle_row(
                    "reduce-motion",
                    &tr("settings-reduce-motion"),
                    &tr("settings-reduce-motion-description"),
                    self.settings.reduce_motion,
                    cx.listener(|this, _event, _window, cx| {
                        this.toggle_reduce_motion(cx);
                    }),
                ),
            ),
        ];
        let chat_rows = vec![
            self.application_target(
                || SettingsTarget::Appearance(AppearanceTarget::ChatFont),
                self.setting_menu_row(
                    &tr("settings-chat-font"),
                    &font_note(crate::ui::typography::ChatFontFamily::parse(
                        &self.settings.chat_font_family,
                    )),
                    SettingMenu::ChatFont,
                    window,
                    cx,
                )
                .into_any_element(),
            ),
            self.application_target(
                || SettingsTarget::Appearance(AppearanceTarget::ChatSize),
                self.setting_menu_row(
                    &tr("settings-text-size"),
                    &tr("settings-text-size-description"),
                    SettingMenu::ChatSize,
                    window,
                    cx,
                )
                .into_any_element(),
            ),
            self.chat_appearance_preview().into_any_element(),
        ];
        let transcript_rows = vec![
            self.application_target(
                || SettingsTarget::Appearance(AppearanceTarget::ToolDetails),
                localized_toggle_row(
                    "show-tool-call-details",
                    &tr("settings-tool-details"),
                    &tr("settings-tool-details-description"),
                    self.settings.tool_details,
                    cx.listener(|this, _event, _window, cx| {
                        this.toggle_tool_details(cx);
                    }),
                ),
            ),
            self.application_target(
                || SettingsTarget::Appearance(AppearanceTarget::ToolSummaries),
                localized_toggle_row(
                    "summarize-tool-calls",
                    &tr("settings-tool-summaries"),
                    &tr("settings-tool-summaries-description"),
                    self.settings.tool_summaries,
                    cx.listener(|this, _event, _window, cx| {
                        this.toggle_tool_summaries(cx);
                    }),
                ),
            ),
        ];
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(page_header(
                &tr("settings-section-appearance"),
                &tr("settings-appearance-subtitle"),
            ))
            .child(subsection_title(&tr("settings-theme-motion")))
            .child(widgets::card_stack(theme_rows))
            .child(subsection_title(&tr("settings-chat-appearance")))
            .child(widgets::card_stack(chat_rows))
            .child(subsection_title(&tr("settings-transcript")))
            .child(widgets::card_stack(transcript_rows))
    }

    fn mode_selector_row(&self, cx: &mut Context<Self>) -> Div {
        let label = tr("settings-appearance-mode");
        let modes = div()
            .id("setting-appearance-mode")
            .role(gpui::Role::RadioGroup)
            .aria_label(label.clone())
            .flex()
            .items_center()
            .gap_0p5()
            .p_0p5()
            .rounded_full()
            .bg(gpui::rgb(theme::bg_input()))
            .border_1()
            .border_color(gpui::rgb(theme::border_subtle()))
            .children(Mode::ALL.into_iter().enumerate().map(|(index, mode)| {
                let active = self.themes.mode == mode;
                let label = tr(match mode {
                    Mode::System => "settings-theme-label-system",
                    Mode::Light => "settings-mode-light",
                    Mode::Dark => "settings-mode-dark",
                });
                let pill = div()
                    .id(gpui::SharedString::from(format!(
                        "setting-mode-{}",
                        mode.as_str()
                    )))
                    .debug_selector(move || format!("setting-mode-{}", mode.as_str()))
                    .role(gpui::Role::RadioButton)
                    .aria_label(label.clone())
                    .aria_toggled(if active {
                        gpui::Toggled::True
                    } else {
                        gpui::Toggled::False
                    })
                    .track_focus(&self.mode_focus[index])
                    .px_2p5()
                    .py_1()
                    .rounded_full()
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .bg(gpui::rgb(if active {
                        theme::bg_default_button()
                    } else {
                        theme::bg_input()
                    }))
                    .text_color(gpui::rgb(if active {
                        theme::text_on_default_button()
                    } else {
                        theme::text_secondary()
                    }))
                    .hover(|style| style.cursor_pointer())
                    .hover_bg(gpui::rgb(if active {
                        theme::bg_default_button()
                    } else {
                        theme::bg_sidebar_row_hover()
                    }))
                    .focus_visible(widgets::focus_ring)
                    .on_click(cx.listener(move |this, _, _, cx| this.choose_mode(mode, cx)))
                    .on_key_down(cx.listener(
                        move |this, event: &gpui::KeyDownEvent, window, cx| {
                            if event.keystroke.key == "space" {
                                cx.stop_propagation();
                                return;
                            }
                            if event.keystroke.modifiers.modified() {
                                return;
                            }
                            let count = Mode::ALL.len();
                            let next = match event.keystroke.key.as_str() {
                                "left" => (index + count - 1) % count,
                                "right" => (index + 1) % count,
                                _ => return,
                            };
                            cx.stop_propagation();
                            window.focus(&this.mode_focus[next], cx);
                            this.choose_mode(Mode::ALL[next], cx);
                        },
                    ))
                    .child(gpui::text!(label));
                self.application_target(
                    || SettingsTarget::Appearance(AppearanceTarget::Mode(mode)),
                    pill,
                )
            }));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_4()
            .child(setting_copy(label, tr("settings-mode-description")))
            .child(modes)
    }

    fn theme_selector_row(&self, cx: &mut Context<Self>) -> Div {
        let active_theme = cx.theme();
        let selected = self.themes.selected(self.appearance);
        let open = self.theme_picker_open;
        let chevron =
            icon("chevron-down", px(14.), active_theme.colors.text_muted).when(open, |el| {
                el.with_transformation(gpui::Transformation::rotate(gpui::radians(
                    std::f32::consts::PI,
                )))
            });
        let toggle = div()
            .id("setting-appearance-toggle")
            .debug_selector(|| "setting-appearance-toggle".to_string())
            .role(gpui::Role::Button)
            .aria_label(tr("settings-appearance-change-theme"))
            .aria_value(theme_label(selected))
            .aria_expanded(open)
            .track_focus(&self.theme_toggle_focus)
            .flex()
            .flex_none()
            .items_center()
            .gap_2p5()
            .pl_2()
            .pr_2p5()
            .py_1p5()
            .rounded(theme::RADIUS_MD)
            .bg(gpui::rgb(theme::bg_input()))
            .border_1()
            .border_color(gpui::rgb(if open {
                theme::composer_focus()
            } else {
                theme::border()
            }))
            .text_xs()
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(gpui::rgb(theme::text_primary()))
            .hover(|style| style.cursor_pointer())
            .hover_bg(gpui::rgb(theme::bg_sidebar_row_hover()))
            .focus_visible(widgets::focus_ring)
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.toggle_theme_picker(cx);
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                // GPUI synthesizes `on_click` on Space/Enter key release for
                // focused clickable elements; stop Space on key-down so
                // Application Vim does not consume it as a leader prefix,
                // without double-toggling the picker.
                if event.keystroke.key == "space" {
                    cx.stop_propagation();
                } else if event.keystroke.key == "escape"
                    && !event.keystroke.modifiers.modified()
                    && this.theme_picker_open
                {
                    cx.stop_propagation();
                    this.toggle_theme_picker(cx);
                }
            }))
            .child(theme_compact_swatch(selected))
            .child(gpui::text!(theme_label(selected)))
            .child(chevron);

        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_4()
            .child(setting_copy(
                tr("settings-appearance"),
                tr(match self.appearance {
                    theme::Appearance::Light => "settings-light-theme-description",
                    theme::Appearance::Dark => "settings-dark-theme-description",
                }),
            ))
            .child(self.application_target(
                || SettingsTarget::Appearance(AppearanceTarget::ThemeToggle),
                toggle,
            ));

        let settings = cx.entity();
        div()
            .flex()
            .flex_col()
            .child(header)
            .child(crate::ui::motion::unfold_lazy(
                "appearance-theme-gallery",
                open,
                move |_, cx| {
                    settings.update(cx, |this, cx| this.theme_gallery(cx).into_any_element())
                },
            ))
    }

    fn theme_gallery(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let selected = self.themes.selected(self.appearance);
        let count = self.appearance.choices().len();
        div()
            .id("setting-value-appearance")
            .role(gpui::Role::RadioGroup)
            .aria_label(tr("settings-appearance"))
            .mt_3()
            .pt_3()
            .border_t_1()
            .border_color(gpui::rgb(theme::border_subtle()))
            .flex()
            .flex_col()
            .gap_3()
            .children(self.appearance.choices().chunks(COLUMNS).enumerate().map(
                |(row_idx, row)| {
                    let line = div().flex().gap_3().children(row.iter().enumerate().map(
                        |(col_idx, &preference)| {
                            let card_index = row_idx * COLUMNS + col_idx;
                            let active = selected == preference;
                            let slug = preference.as_str();
                            let card = div()
                                .id(gpui::SharedString::from(format!(
                                    "setting-appearance-{slug}"
                                )))
                                .debug_selector(move || format!("setting-appearance-{slug}"))
                                .role(gpui::Role::RadioButton)
                                .aria_label(theme_label(preference))
                                .aria_toggled(if active {
                                    gpui::Toggled::True
                                } else {
                                    gpui::Toggled::False
                                })
                                .track_focus(&self.theme_card_focus[card_index])
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .rounded(theme::RADIUS_MD)
                                .hover(|style| style.cursor_pointer())
                                .focus_visible(widgets::focus_ring_on(gpui::rgb(
                                    theme::bg_elevated(),
                                )))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.choose_theme(preference, cx);
                                }))
                                .on_key_down(cx.listener(
                                    move |this, event: &gpui::KeyDownEvent, window, cx| {
                                        if let Some(next) = adjacent_card(card_index, count, event)
                                        {
                                            cx.stop_propagation();
                                            window.focus(&this.theme_card_focus[next], cx);
                                        } else if event.keystroke.key == "space" {
                                            cx.stop_propagation();
                                        } else if event.keystroke.key == "escape"
                                            && !event.keystroke.modifiers.modified()
                                            && this.theme_picker_open
                                        {
                                            cx.stop_propagation();
                                            window.focus(&this.theme_toggle_focus, cx);
                                            this.toggle_theme_picker(cx);
                                        }
                                    },
                                ))
                                .child(theme_preview_card(preference, active))
                                .child(
                                    div()
                                        .px_0p5()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .truncate()
                                                .font_weight(if active {
                                                    gpui::FontWeight::SEMIBOLD
                                                } else {
                                                    gpui::FontWeight::MEDIUM
                                                })
                                                .text_color(gpui::rgb(if active {
                                                    theme::text_primary()
                                                } else {
                                                    theme::text_secondary()
                                                }))
                                                .child(gpui::text!(
                                                    id = ("theme-card-label", preference as usize),
                                                    theme_label(preference)
                                                )),
                                        )
                                        .when(active, |el| {
                                            el.child(icon("check", px(12.), theme::accent()))
                                        }),
                                );
                            // Equal-width, shrinkable flex sizing lives on
                            // the row's direct child so `application_target`'s
                            // wrapper div never disturbs the gallery layout.
                            let bounds_slot = self.theme_card_bounds.clone();
                            div()
                                .flex_1()
                                .min_w_0()
                                .on_children_prepainted(move |children, _, _| {
                                    if let Some(&bounds) = children.first() {
                                        bounds_slot.borrow_mut()[card_index] = Some(bounds);
                                    }
                                })
                                .child(self.application_target(
                                    || {
                                        SettingsTarget::Appearance(AppearanceTarget::Theme(
                                            preference,
                                        ))
                                    },
                                    card,
                                ))
                        },
                    ));
                    // Keep the last row aligned without creating extra radio buttons.
                    line.children((row.len()..COLUMNS).map(|_| div().flex_1().min_w_0()))
                },
            ))
    }

    fn chat_appearance_preview(&self) -> Div {
        let family = crate::ui::typography::ChatFontFamily::parse(&self.settings.chat_font_family);
        let size = crate::ui::typography::clamp_chat_font_size(self.settings.chat_font_size);
        let speaker = |name: gpui::SharedString| {
            div()
                .text_xs()
                .font_family(crate::assets::FONT_BODY)
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(gpui::rgb(theme::text_muted()))
                .child(name)
        };
        // The settings pane and user bubbles both sit on elevated fills in
        // dark mode. Recess a real chat well (`bg_app`) so assistant text
        // and the user bubble separate from the card, matching the transcript.
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_family(crate::assets::FONT_BODY)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(gpui::rgb(theme::text_muted()))
                    .flex()
                    .flex_wrap()
                    .child(tr("settings-preview"))
                    .child(format!(" · {} · {size} px", font_label(family))),
            )
            .child(
                div()
                    .w_full()
                    .rounded(theme::RADIUS_MD)
                    .border_1()
                    .border_color(gpui::rgb(theme::border()))
                    .bg(gpui::rgb(if theme::is_light() {
                        theme::bg_sidebar()
                    } else {
                        theme::bg_app()
                    }))
                    .px_3()
                    .py_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        crate::ui::typography::chat_reading(div())
                            .max_w(gpui::relative(0.82))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .text_color(gpui::rgb(theme::text_primary()))
                            .child(speaker(tr("settings-preview-assistant")))
                            .child(tr("settings-preview-text"))
                            .child(
                                div()
                                    .font_weight(crate::ui::typography::emphasis_weight())
                                    .child(tr("settings-preview-bold")),
                            ),
                    )
                    .child(
                        div().w_full().flex().justify_end().child(
                            crate::ui::typography::chat_reading(div())
                                .px_3()
                                .py_2()
                                .rounded(theme::RADIUS_MD)
                                .bg(gpui::rgb(theme::bg_user_bubble()))
                                .border_1()
                                .border_color(gpui::rgb(theme::user_bubble_border()))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .text_color(gpui::rgb(theme::text_primary()))
                                // Muted text falls short on the bubble.
                                .child(
                                    speaker(tr("settings-preview-you"))
                                        .text_color(gpui::rgb(theme::text_secondary())),
                                )
                                .child(tr("settings-preview-reply")),
                        ),
                    ),
            )
    }
}

fn localized_toggle_row(
    slug: &'static str,
    title: &str,
    description: &str,
    on: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<Div> {
    div()
        .id(gpui::SharedString::from(format!("setting-{slug}")))
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .hover(|style| style.cursor_pointer())
        .on_click(on_click)
        .child(setting_copy(title, description))
        .child(widgets::switch(
            gpui::SharedString::from(format!("setting-switch-{slug}")),
            on,
        ))
}
pub(super) fn theme_label(value: theme::Preference) -> gpui::SharedString {
    tr(value.i18n_key())
}

const COLUMNS: usize = 3;

fn adjacent_card(index: usize, count: usize, event: &gpui::KeyDownEvent) -> Option<usize> {
    if event.keystroke.modifiers.modified() {
        return None;
    }
    match event.keystroke.key.as_str() {
        "left" if !index.is_multiple_of(COLUMNS) => Some(index - 1),
        "right" if index % COLUMNS + 1 < COLUMNS && index + 1 < count => Some(index + 1),
        "up" => index.checked_sub(COLUMNS),
        "down" if index + COLUMNS < count => Some(index + COLUMNS),
        _ => None,
    }
}

fn wall(preference: Preference) -> &'static str {
    match preference {
        Preference::Light => "themes/cloud.png",
        Preference::System | Preference::Dark => "themes/graphite.png",
        Preference::Mecha => "themes/mecha.png",
        Preference::Carbon => "themes/carbon.png",
        Preference::Titanium => "themes/titanium.png",
        Preference::ChristmasLight => "themes/christmas-light.png",
        Preference::Christmas => "themes/christmas.png",
        Preference::Dracula => "themes/dracula.png",
        Preference::Patina => "themes/patina.png",
        Preference::Steel => "themes/steel.png",
        Preference::Olive => "themes/olive.png",
        Preference::Enamel => "themes/enamel.png",
        Preference::Gilded => "themes/gilded.png",
    }
}

fn theme_compact_swatch(preference: Preference) -> Div {
    div().w(px(40.)).h(px(25.)).flex_none().child(
        gpui::img(wall(preference))
            .size_full()
            .rounded(px(5.))
            .object_fit(gpui::ObjectFit::Cover),
    )
}

fn theme_preview_card(preference: Preference, active: bool) -> Div {
    let radius = px(10.);
    div()
        .relative()
        .w_full()
        .aspect_ratio(1.6)
        .rounded(radius)
        .overflow_hidden()
        .child(
            gpui::img(wall(preference))
                .absolute()
                .inset_0()
                .size_full()
                .rounded(radius)
                .object_fit(gpui::ObjectFit::Cover),
        )
        .children(
            preference
                .fixed_palette()
                .map(|id| mini_window(theme::palette_for(id), preference.as_str())),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(radius)
                .when(active, |ring| {
                    ring.border_2().border_color(gpui::rgb(theme::accent_ink()))
                })
                .when(!active, |ring| {
                    ring.border_1().border_color(gpui::rgba(0x7f7f7f4d))
                }),
        )
}

/// A miniature Maple window in a look's own colors: a sidebar with the
/// window controls and a selected row, a message, a tool card and the
/// composer with its send button. The composer keeps its place at the
/// bottom; on a small tile the transcript above it gives up its last lines.
fn mini_window(look: &'static theme::Theme, slug: &'static str) -> Div {
    const RADIUS: f32 = 6.;
    let colors = &look.colors;
    let faint = colors.text_faint;
    let line = move |width: f32| {
        div()
            .flex_none()
            .h(px(3.))
            .w(gpui::relative(width))
            .rounded(px(2.))
            .bg(gpui::rgb(faint))
            .opacity(0.8)
    };
    let control = |color: u32| div().size(px(4.)).rounded_full().bg(gpui::rgb(color));
    let shadow = if look.is_light() {
        vec![
            BoxShadow::new(px(0.), px(0.), gpui::hsla(0., 0., 0., 0.16)).spread_radius(px(0.5)),
            BoxShadow::new(px(0.), px(7.), gpui::hsla(0.11, 0.6, 0.1, 0.2)).blur_radius(px(16.)),
            BoxShadow::new(px(0.), px(1.), gpui::hsla(0., 0., 0., 0.1)).blur_radius(px(3.)),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.), px(0.), gpui::hsla(0., 0., 1., 0.13)).spread_radius(px(0.5)),
            BoxShadow::new(px(0.), px(7.), gpui::hsla(0., 0., 0., 0.45)).blur_radius(px(16.)),
            BoxShadow::new(px(0.), px(1.), gpui::hsla(0., 0., 0., 0.3)).blur_radius(px(3.)),
        ]
    };
    div()
        .debug_selector(move || format!("setting-theme-window-{slug}"))
        .absolute()
        .left(gpui::relative(0.09))
        .right(gpui::relative(0.09))
        .top(gpui::relative(0.12))
        .bottom(gpui::relative(0.12))
        .flex()
        .rounded(px(RADIUS))
        .shadow(shadow)
        .child(
            div()
                .w(gpui::relative(0.28))
                .h_full()
                .flex_none()
                .overflow_hidden()
                .rounded_l(px(RADIUS))
                .bg(gpui::rgb(colors.bg_sidebar))
                .flex()
                .flex_col()
                .gap(px(5.))
                .px(px(6.))
                .pt(px(6.))
                .pb(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .gap(px(2.5))
                        .mb(px(2.))
                        .child(control(0xec6765))
                        .child(control(0xf2ca44))
                        .child(control(0x65c466)),
                )
                .child(
                    div()
                        .flex_none()
                        .h(px(8.))
                        .w_full()
                        .rounded(px(3.))
                        .bg(gpui::rgb(colors.bg_sidebar_row_selected)),
                )
                .child(line(0.8))
                .child(line(0.58))
                .child(line(0.7)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .overflow_hidden()
                .rounded_r(px(RADIUS))
                .bg(gpui::rgb(colors.bg_app))
                .flex()
                .flex_col()
                .gap(px(5.))
                .px(px(9.))
                .pt(px(9.))
                .pb(px(7.))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .child(
                            div().flex().flex_none().justify_end().child(
                                div()
                                    .w(gpui::relative(0.46))
                                    .h(px(10.))
                                    .rounded(px(4.))
                                    .bg(gpui::rgb(colors.bg_user_bubble))
                                    .border_1()
                                    .border_color(gpui::rgb(colors.user_bubble_border)),
                            ),
                        )
                        .child(line(0.88))
                        .child(line(0.64))
                        .child(
                            div()
                                .flex_none()
                                .h(px(10.))
                                .w_full()
                                .rounded(px(3.))
                                .bg(gpui::rgb(colors.bg_tool_card))
                                .border_1()
                                .border_color(gpui::rgb(colors.border)),
                        )
                        .child(line(0.76)),
                )
                .child(
                    div()
                        .flex_none()
                        .h(px(16.))
                        .w_full()
                        .rounded(px(5.))
                        .bg(gpui::rgb(colors.bg_input))
                        .border_1()
                        .border_color(gpui::rgb(colors.border))
                        .flex()
                        .items_center()
                        .pl(px(6.))
                        .pr(px(3.))
                        .child(
                            div()
                                .w(gpui::relative(0.34))
                                .h(px(3.))
                                .rounded(px(2.))
                                .bg(gpui::rgb(faint))
                                .opacity(0.75),
                        )
                        .child(
                            div()
                                .debug_selector(move || format!("setting-theme-send-{slug}"))
                                .ml_auto()
                                .size(px(10.))
                                .rounded_full()
                                .bg(gpui::linear_gradient(
                                    180.,
                                    gpui::linear_color_stop(gpui::rgb(colors.send_top), 0.),
                                    gpui::linear_color_stop(gpui::rgb(colors.send_bottom), 1.),
                                )),
                        ),
                ),
        )
}

pub(super) fn font_label(value: crate::ui::typography::ChatFontFamily) -> gpui::SharedString {
    match value {
        crate::ui::typography::ChatFontFamily::System => tr("settings-font-label-system"),
        crate::ui::typography::ChatFontFamily::Manrope => tr("settings-font-label-manrope"),
        crate::ui::typography::ChatFontFamily::Geist => tr("settings-font-label-geist"),
        crate::ui::typography::ChatFontFamily::Serif => tr("settings-font-label-serif"),
    }
}
pub(super) fn font_note(value: crate::ui::typography::ChatFontFamily) -> gpui::SharedString {
    match value {
        crate::ui::typography::ChatFontFamily::System => tr("settings-font-note-system"),
        crate::ui::typography::ChatFontFamily::Manrope => tr("settings-font-note-manrope"),
        crate::ui::typography::ChatFontFamily::Geist => tr("settings-font-note-geist"),
        crate::ui::typography::ChatFontFamily::Serif => tr("settings-font-note-serif"),
    }
}
pub(super) fn voice_label(id: &str) -> String {
    match id {
        "neutral_female" => tr("settings-voice-neutral-female").to_string(),
        "neutral_male" => tr("settings-voice-neutral-male").to_string(),
        "casual_female" => tr("settings-voice-casual-female").to_string(),
        "casual_male" => tr("settings-voice-casual-male").to_string(),
        "cheerful_female" => tr("settings-voice-cheerful-female").to_string(),
        "ar_male" => tr("settings-voice-ar-male").to_string(),
        "de_female" => tr("settings-voice-de-female").to_string(),
        "de_male" => tr("settings-voice-de-male").to_string(),
        "es_female" => tr("settings-voice-es-female").to_string(),
        "es_male" => tr("settings-voice-es-male").to_string(),
        "fr_female" => tr("settings-voice-fr-female").to_string(),
        "fr_male" => tr("settings-voice-fr-male").to_string(),
        "hi_female" => tr("settings-voice-hi-female").to_string(),
        "hi_male" => tr("settings-voice-hi-male").to_string(),
        "it_female" => tr("settings-voice-it-female").to_string(),
        "it_male" => tr("settings-voice-it-male").to_string(),
        "nl_female" => tr("settings-voice-nl-female").to_string(),
        "nl_male" => tr("settings-voice-nl-male").to_string(),
        "pt_female" => tr("settings-voice-pt-female").to_string(),
        "pt_male" => tr("settings-voice-pt-male").to_string(),
        _ => id.to_owned(),
    }
}
