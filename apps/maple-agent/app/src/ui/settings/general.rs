//! General settings presentation; persisted values and element IDs stay stable.
use super::*;
use crate::ui::i18n::tr;
use crate::ui::theme::{ActiveTheme as _, Mode};

impl SettingsScreen {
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
        let voice_rows = vec![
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

        let count = self.appearance.choices().len();
        let gallery = div()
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
            ));

        div()
            .flex()
            .flex_col()
            .child(header)
            .child(crate::ui::motion::unfold(
                "appearance-theme-gallery",
                open,
                gallery,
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

fn theme_compact_swatch(preference: theme::Preference) -> Div {
    let frame = div()
        .w(px(34.))
        .h(px(22.))
        .rounded(px(5.))
        .overflow_hidden()
        .border_1()
        .border_color(gpui::rgb(theme::border()))
        .flex();
    match preference.fixed_palette() {
        None => {
            let light = theme::palette_for(theme::PaletteId::Light);
            let dark = theme::palette_for(theme::PaletteId::Dark);
            frame
                .child(
                    div()
                        .w_1_2()
                        .h_full()
                        .bg(gpui::rgb(light.colors.bg_app))
                        .p(px(3.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .w(px(8.))
                                .h(px(2.))
                                .rounded_full()
                                .bg(gpui::rgb(light.colors.border_strong)),
                        )
                        .child(
                            div()
                                .w(px(10.))
                                .h(px(2.))
                                .rounded_full()
                                .bg(gpui::rgb(light.colors.border)),
                        ),
                )
                .child(
                    div()
                        .w_1_2()
                        .h_full()
                        .bg(gpui::rgb(dark.colors.bg_app))
                        .p(px(3.))
                        .flex()
                        .flex_col()
                        .justify_between()
                        .child(
                            div()
                                .w(px(9.))
                                .h(px(2.))
                                .rounded_full()
                                .bg(gpui::rgb(dark.colors.border_strong)),
                        )
                        .child(
                            div().w_full().flex().justify_end().child(
                                div()
                                    .size(px(4.5))
                                    .rounded_full()
                                    .bg(gpui::rgb(dark.colors.accent)),
                            ),
                        ),
                )
        }
        Some(palette_id) => {
            let t = theme::palette_for(palette_id);
            frame
                .child(
                    div()
                        .w(px(10.))
                        .h_full()
                        .bg(gpui::rgb(t.colors.bg_sidebar))
                        .border_r_1()
                        .border_color(gpui::rgb(t.colors.border_subtle)),
                )
                .child(
                    div()
                        .flex_1()
                        .h_full()
                        .bg(gpui::rgb(t.colors.bg_app))
                        .p(px(3.))
                        .flex()
                        .flex_col()
                        .justify_between()
                        .child(
                            div()
                                .w(px(12.))
                                .h(px(2.))
                                .rounded_full()
                                .bg(gpui::rgb(t.colors.border_strong)),
                        )
                        .child(
                            div().w_full().flex().justify_end().child(
                                div()
                                    .size(px(5.))
                                    .rounded_full()
                                    .bg(gpui::rgb(t.colors.accent)),
                            ),
                        ),
                )
        }
    }
}

fn theme_preview_card(preference: theme::Preference, active: bool) -> Div {
    let bezel_bg = match preference.fixed_palette() {
        Some(id) => theme::palette_for(id).finish.bezel_background(),
        None => gpui::linear_gradient(
            135.,
            gpui::linear_color_stop(gpui::rgb(0xe8e9f0), 0.),
            gpui::linear_color_stop(gpui::rgb(0x23242c), 1.),
        )
        .color_space(gpui::ColorSpace::Oklab),
    };
    let bezel_border = match preference.fixed_palette() {
        Some(id) => theme::palette_for(id).finish.bezel_border,
        None => theme::border(),
    };
    let inner = match preference.fixed_palette() {
        None => theme_preview_auto_window(),
        Some(id) => theme_preview_palette_window(theme::palette_for(id)),
    };

    div()
        .w_full()
        .p(px(5.))
        .rounded(theme::RADIUS_MD)
        .bg(bezel_bg)
        .when(active, |el| {
            el.border_2().border_color(gpui::rgb(theme::accent()))
        })
        .when(!active, |el| {
            el.border_1().border_color(gpui::rgb(bezel_border))
        })
        .shadow(vec![gpui::BoxShadow {
            color: gpui::hsla(0., 0., 1., 0.14),
            offset: gpui::point(px(0.), px(1.)),
            blur_radius: px(0.),
            spread_radius: px(0.),
            inset: true,
        }])
        .child(inner)
}

fn theme_preview_auto_window() -> Div {
    let light = theme::palette_for(theme::PaletteId::Light);
    let dark = theme::palette_for(theme::PaletteId::Dark);
    let dot = |color: u32| div().size(px(3.5)).rounded_full().bg(gpui::rgb(color));
    div()
        .w_full()
        .h(px(74.))
        .rounded(px(7.))
        .overflow_hidden()
        .border_1()
        .border_color(gpui::rgb(dark.colors.border_subtle))
        .flex()
        .child(
            div()
                .w_1_2()
                .h_full()
                .flex()
                .bg(gpui::rgb(light.colors.bg_app))
                .child(
                    div()
                        .w(px(22.))
                        .h_full()
                        .bg(gpui::rgb(light.colors.bg_sidebar))
                        .border_r_1()
                        .border_color(gpui::rgb(light.colors.border_subtle))
                        .p(px(4.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .flex()
                                .gap(px(2.))
                                .child(dot(light.colors.border_strong))
                                .child(dot(light.colors.border_strong)),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(3.5))
                                .rounded_full()
                                .bg(gpui::rgb(light.colors.bg_sidebar_row_selected)),
                        )
                        .child(
                            div()
                                .w_3_4()
                                .h(px(3.))
                                .rounded_full()
                                .bg(gpui::rgb(light.colors.border)),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .h_full()
                        .p(px(5.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .w_full()
                                .h(px(3.5))
                                .rounded_full()
                                .bg(gpui::rgb(light.colors.text_secondary))
                                .opacity(0.45),
                        )
                        .child(
                            div()
                                .w_3_4()
                                .h(px(3.))
                                .rounded_full()
                                .bg(gpui::rgb(light.colors.text_muted))
                                .opacity(0.4),
                        ),
                ),
        )
        .child(
            div()
                .w_1_2()
                .h_full()
                .bg(gpui::rgb(dark.colors.bg_app))
                .border_l_1()
                .border_color(gpui::rgb(dark.colors.border_subtle))
                .p(px(5.))
                .flex()
                .flex_col()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div().w_full().flex().justify_end().child(
                                div()
                                    .w_3_4()
                                    .h(px(7.))
                                    .rounded(px(3.))
                                    .bg(gpui::rgb(dark.colors.bg_user_bubble))
                                    .border_1()
                                    .border_color(gpui::rgb(dark.colors.user_bubble_border)),
                            ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(3.))
                                .rounded_full()
                                .bg(gpui::rgb(dark.colors.text_primary))
                                .opacity(0.45),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(14.))
                        .rounded(px(4.))
                        .bg(gpui::rgb(dark.colors.bg_input))
                        .border_1()
                        .border_color(gpui::rgb(dark.colors.composer_frame_border))
                        .px(px(4.))
                        .flex()
                        .items_center()
                        .justify_end()
                        .child(div().size(px(8.)).rounded_full().bg(gpui::linear_gradient(
                            180.,
                            gpui::linear_color_stop(gpui::rgb(dark.colors.send_top), 0.),
                            gpui::linear_color_stop(gpui::rgb(dark.colors.send_bottom), 1.),
                        ))),
                ),
        )
}

fn theme_preview_palette_window(t: &'static theme::Theme) -> Div {
    let dot = |color: u32| div().size(px(3.5)).rounded_full().bg(gpui::rgb(color));
    div()
        .w_full()
        .h(px(74.))
        .rounded(px(7.))
        .overflow_hidden()
        .border_1()
        .border_color(gpui::rgb(t.colors.border_subtle))
        .flex()
        .child(
            div()
                .w(px(34.))
                .h_full()
                .bg(gpui::rgb(t.colors.bg_sidebar))
                .border_r_1()
                .border_color(gpui::rgb(t.colors.border_subtle))
                .p(px(5.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .flex()
                        .gap(px(2.5))
                        .child(dot(t.colors.border_strong))
                        .child(dot(t.colors.border_strong))
                        .child(dot(t.colors.border_strong)),
                )
                .child(
                    div()
                        .mt(px(2.))
                        .w_full()
                        .h(px(4.))
                        .rounded_full()
                        .bg(gpui::rgb(t.colors.bg_sidebar_row_selected)),
                )
                .child(
                    div()
                        .w_4_5()
                        .h(px(3.))
                        .rounded_full()
                        .bg(gpui::rgb(t.colors.border)),
                )
                .child(
                    div()
                        .w_2_3()
                        .h(px(3.))
                        .rounded_full()
                        .bg(gpui::rgb(t.colors.border_subtle)),
                ),
        )
        .child(
            div()
                .flex_1()
                .h_full()
                .bg(gpui::rgb(t.colors.bg_app))
                .p(px(6.))
                .flex()
                .flex_col()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div().w_full().flex().justify_end().child(
                                div()
                                    .w_3_5()
                                    .h(px(8.))
                                    .rounded(px(3.))
                                    .bg(gpui::rgb(t.colors.bg_user_bubble))
                                    .border_1()
                                    .border_color(gpui::rgb(t.colors.user_bubble_border)),
                            ),
                        )
                        .child(
                            div()
                                .w_4_5()
                                .h(px(3.5))
                                .rounded_full()
                                .bg(gpui::rgb(t.colors.text_primary))
                                .opacity(0.55),
                        )
                        .child(
                            div()
                                .w_3_5()
                                .h(px(3.))
                                .rounded_full()
                                .bg(gpui::rgb(t.colors.text_muted))
                                .opacity(0.45),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(15.))
                        .rounded(px(4.5))
                        .bg(gpui::rgb(t.colors.bg_input))
                        .border_1()
                        .border_color(gpui::rgb(t.colors.composer_frame_border))
                        .px(px(4.5))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .w_2_5()
                                .h(px(2.5))
                                .rounded_full()
                                .bg(gpui::rgb(t.colors.text_muted))
                                .opacity(0.45),
                        )
                        .child(div().size(px(8.5)).rounded_full().bg(gpui::linear_gradient(
                            180.,
                            gpui::linear_color_stop(gpui::rgb(t.colors.send_top), 0.),
                            gpui::linear_color_stop(gpui::rgb(t.colors.send_bottom), 1.),
                        ))),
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
