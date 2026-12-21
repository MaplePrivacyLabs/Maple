//! General settings presentation; persisted values and element IDs stay stable.
use super::*;
use crate::ui::i18n::tr;
use crate::ui::theme::{ActiveTheme as _, Mode, Preference};
use gpui::BoxShadow;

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
            self.reduce_motion_row(cx).into_any_element(),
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

    fn reduce_motion_row(&self, cx: &mut Context<Self>) -> Div {
        let title = tr("settings-reduce-motion");
        let description = tr("settings-reduce-motion-description");
        let on = self.settings.reduce_motion;
        let row = div()
            .id("setting-reduce-motion")
            .debug_selector(|| "setting-reduce-motion".to_string())
            .role(gpui::Role::Switch)
            .aria_label(title.clone())
            .aria_description(description.clone())
            .aria_toggled(if on {
                gpui::Toggled::True
            } else {
                gpui::Toggled::False
            })
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .rounded(theme::RADIUS_SM)
            .focus_visible(widgets::focus_ring_on(gpui::rgb(theme::bg_elevated())))
            .hover(|style| style.cursor_pointer())
            .on_click(cx.listener(|this, _event, _window, cx| this.toggle_reduce_motion(cx)))
            .child(setting_copy(title, description))
            .child(widgets::switch_track(on).id("setting-switch-reduce-motion"));
        self.theme_control(REDUCE_MOTION_INDEX, AppearanceTarget::ReduceMotion, row, cx)
    }

    fn theme_control(
        &self,
        index: usize,
        target: AppearanceTarget,
        control: impl gpui::StatefulInteractiveElement + IntoElement,
        cx: &mut Context<Self>,
    ) -> Div {
        let control = control
            .track_focus(&self.theme_focus[index])
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                // GPUI activates clickable controls on Space/Enter key release.
                // Keep Space out of the Vim leader without double-activating.
                if event.keystroke.key == "space" {
                    cx.stop_propagation();
                } else if event.keystroke.key == "escape"
                    && !event.keystroke.modifiers.modified()
                    && this.theme_picker_open
                {
                    cx.stop_propagation();
                    window.focus(&this.theme_focus[THEME_TOGGLE_INDEX], cx);
                    this.toggle_theme_picker(cx);
                }
            }));
        let bounds_slot = self.theme_bounds.clone();
        div()
            .min_w_0()
            .on_children_prepainted(move |children, _, _| {
                if let Some(&bounds) = children.first() {
                    bounds_slot.borrow_mut()[index] = Some(bounds);
                }
            })
            .child(self.application_target(|| SettingsTarget::Appearance(target), control))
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
            .child(self.theme_control(
                THEME_TOGGLE_INDEX,
                AppearanceTarget::ThemeToggle,
                toggle,
                cx,
            ));

        let settings = cx.entity();
        let last_height = self.gallery_height.clone();
        let motion_focus = self.theme_focus[REDUCE_MOTION_INDEX].clone();
        let screen = cx.weak_entity();
        div()
            .flex()
            .flex_col()
            // Escape followed by Tab can focus the motion switch before the
            // fold finishes. Follow it as the gallery shrinks, never on scroll.
            .on_children_prepainted(move |children, window, cx| {
                let Some(gallery) = children.get(1) else {
                    return;
                };
                let height = gallery.size.height;
                if last_height.replace(height) != height && motion_focus.is_focused(window) {
                    let screen = screen.clone();
                    cx.defer(move |cx| {
                        let _ = screen.update(cx, |this, cx| {
                            this.reveal_theme_control(REDUCE_MOTION_INDEX, cx)
                        });
                    });
                }
            })
            .child(header)
            .child(crate::ui::motion::unfold_lazy(
                "appearance-theme-gallery",
                open,
                move |_, cx| {
                    settings.update(cx, |this, cx| {
                        // Keep the gap *inside* the measured body while folding.
                        div()
                            .pt_3()
                            .child(this.theme_gallery(cx))
                            .into_any_element()
                    })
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
                            self.theme_card(
                                preference,
                                row_idx * COLUMNS + col_idx,
                                count,
                                selected == preference,
                                cx,
                            )
                        },
                    ));
                    // Keep the last row aligned without creating extra radio buttons.
                    line.children((row.len()..COLUMNS).map(|_| div().flex_1().min_w_0()))
                },
            ))
    }

    fn theme_card(
        &self,
        preference: Preference,
        index: usize,
        count: usize,
        active: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let slug = preference.as_str();
        let name = theme_label(preference);
        let illustrated = preference
            .fixed_palette()
            .is_some_and(|id| id.theme().scene.is_some());
        let description = illustrated.then(|| {
            tr(if cx.reduce_motion() {
                "settings-theme-motion-paused"
            } else {
                "settings-theme-animated"
            })
        });
        let card = div()
            .id(gpui::SharedString::from(format!(
                "setting-appearance-{slug}"
            )))
            .w_full()
            .flex()
            .flex_col()
            .gap_1p5()
            .rounded(theme::RADIUS_MD)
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
                            .min_w_0()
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
                                name.clone()
                            )),
                    )
                    .when(illustrated, |row| {
                        row.child(icon("wand-sparkles", px(12.), theme::accent_ink()))
                    })
                    .when(active, |row| {
                        row.child(icon("check", px(12.), theme::accent()))
                    }),
            );

        // A closing gallery still paints. Retire pointer, keyboard, radio and
        // Vim targets as soon as it closes, before the next event arrives.
        if !self.theme_picker_open {
            return div().min_w_0().flex_1().child(card);
        }
        let card = card
            .debug_selector(move || format!("setting-appearance-{slug}"))
            .role(gpui::Role::RadioButton)
            .aria_label(name)
            .when_some(description, |card, text| {
                card.aria_description(text.clone())
                    .tooltip(widgets::tooltip(text, None))
            })
            .aria_toggled(if active {
                gpui::Toggled::True
            } else {
                gpui::Toggled::False
            })
            .hover(|style| style.cursor_pointer())
            .focus_visible(widgets::focus_ring_on(gpui::rgb(theme::bg_elevated())))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.choose_theme(preference, cx);
            }))
            .on_key_down(
                cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                    if let Some(next) = adjacent_card(index, count, event) {
                        cx.stop_propagation();
                        window.focus(&this.theme_focus[next + 1], cx);
                    }
                }),
            );

        self.theme_control(index + 1, AppearanceTarget::Theme(preference), card, cx)
            .flex_1()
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

fn wall(preference: Preference) -> Option<&'static str> {
    Some(match preference {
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
        Preference::WinterVillage => return None,
    })
}

fn theme_compact_swatch(preference: Preference) -> Div {
    let radius = px(5.);
    let base = div().w(px(40.)).h(px(25.)).flex_none().rounded(radius);
    if let Some(path) = wall(preference) {
        return base.child(
            gpui::img(path)
                .size_full()
                .rounded(radius)
                .object_fit(gpui::ObjectFit::Cover),
        );
    }
    let palette = preference.fixed_palette().expect("scene palette").theme();
    base.relative()
        .overflow_hidden()
        .bg(gpui::rgb(palette.colors.bg_app))
        .when_some(palette.scene, |swatch, scene| {
            swatch.child(scene.portrait())
        })
}

fn theme_preview_card(preference: Preference, active: bool) -> Div {
    let radius = px(10.);
    let palette = preference.fixed_palette().expect("gallery choice").theme();
    div()
        .relative()
        .w_full()
        .aspect_ratio(1.6)
        .rounded(radius)
        .overflow_hidden()
        .map(|card| {
            let miniature = mini_window(palette, preference.as_str());
            if let Some(scene) = palette.scene {
                // The miniature sits above the still landscape. No ambient
                // surface or animation clock is installed in Settings.
                card.bg(gpui::rgb(palette.colors.bg_app))
                    .child(
                        miniature
                            .left(gpui::relative(0.16))
                            .right(gpui::relative(0.16))
                            .top(gpui::relative(0.07))
                            .bottom(gpui::relative(0.40)),
                    )
                    .child(theme::scene::preview(scene))
            } else {
                card.child(
                    gpui::img(wall(preference).expect("palette wallpaper"))
                        .absolute()
                        .inset_0()
                        .size_full()
                        .rounded(radius)
                        .object_fit(gpui::ObjectFit::Cover),
                )
                .child(miniature)
            }
        })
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
