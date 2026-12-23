//! The invitation is seasonal. The two palettes themselves are always available.
use super::{ChatScreen, theme, tr, widgets};
use crate::settings::AppSettings;
use chrono::{Datelike, NaiveDate};
use gpui::{Context, Div, EventEmitter, div, prelude::*, px};

#[derive(Clone, Copy)]
pub(crate) enum HolidayResponse {
    Try(theme::Appearance),
    Dismiss,
}

impl EventEmitter<HolidayResponse> for ChatScreen {}

impl HolidayResponse {
    pub(crate) fn apply_to(
        self,
        year: i32,
        selection: &mut theme::Selection,
        settings: &mut AppSettings,
    ) -> Option<(theme::Appearance, theme::Preference)> {
        settings.holiday_notice_year = Some(year);
        let Self::Try(appearance) = self else {
            return None;
        };
        let choice = match appearance {
            theme::Appearance::Light => theme::Preference::ChristmasLight,
            theme::Appearance::Dark => theme::Preference::Christmas,
        };
        selection.choose(appearance, choice);
        match appearance {
            theme::Appearance::Light => settings.light_theme = Some(choice.as_str().into()),
            theme::Appearance::Dark => settings.dark_theme = Some(choice.as_str().into()),
        }
        Some((appearance, choice))
    }

    #[cfg(test)]
    pub(crate) fn apply(self, year: i32, settings: &mut AppSettings) -> Option<theme::Selection> {
        let mut selection = theme::Selection::read(settings);
        let changed = self.apply_to(year, &mut selection, settings);
        if changed.is_some() {
            selection.write(settings);
            Some(selection)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Invitation {
    answered: Option<i32>,
    selected: bool,
}

impl Invitation {
    pub(super) fn read(settings: &AppSettings) -> Self {
        let selection = theme::Selection::read(settings);
        Self {
            answered: settings.holiday_notice_year,
            selected: selection.selected(theme::Appearance::Light)
                == theme::Preference::ChristmasLight
                || matches!(
                    selection.selected(theme::Appearance::Dark),
                    theme::Preference::Christmas | theme::Preference::WinterVillage
                ),
        }
    }

    fn visible(self, today: NaiveDate) -> bool {
        today.month() == 12 && self.answered != Some(today.year()) && !self.selected
    }
}

impl ChatScreen {
    pub(crate) fn sync_invitation(&mut self, settings: &AppSettings, cx: &mut Context<Self>) {
        self.invitation = Invitation::read(settings);
        cx.notify();
    }

    pub(super) fn holiday_notice(&self, today: NaiveDate, cx: &mut Context<Self>) -> Option<Div> {
        if self.booting || self.update_notice().is_some() || !self.invitation.visible(today) {
            return None;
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
                    widgets::ghost_button("try-christmas")
                        .debug_selector(|| "try-christmas".to_string())
                        .flex_1()
                        .min_w_0()
                        .h_auto()
                        .rounded(theme::RADIUS_MD)
                        .p_1()
                        .gap_2()
                        .justify_start()
                        .tab_index(6)
                        .on_key_down(Self::sidebar_button_key_down)
                        .child(
                            gpui::img(if theme::is_light() {
                                "materials/christmas-light-tree.png"
                            } else {
                                "materials/christmas-tree.png"
                            })
                            .size(px(38.)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .child(gpui::text!(tr("christmas-invite")))
                                .child(
                                    div()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(gpui::rgb(theme::accent_ink()))
                                        .child(gpui::text!(tr("christmas-try"))),
                                ),
                        )
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(HolidayResponse::Try(theme::active().appearance));
                        })),
                )
                .child(
                    widgets::icon_button(
                        "dismiss-christmas",
                        "x",
                        tr("native-dismiss"),
                        px(14.),
                        theme::text_muted(),
                    )
                    .tab_index(7)
                    .on_key_down(Self::sidebar_button_key_down)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(HolidayResponse::Dismiss))),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use theme::{Appearance, Mode, Preference, Selection};

    #[test]
    fn an_existing_village_choice_suppresses_the_offer_even_in_light_mode() {
        let mut settings = AppSettings::default();
        let mut selection = Selection::read(&settings);
        selection.mode = Mode::Light;
        assert!(selection.choose(Appearance::Dark, Preference::WinterVillage));
        selection.write(&mut settings);
        let december = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        assert!(!Invitation::read(&settings).visible(december));
        assert_eq!(settings.holiday_notice_year, None);
    }

    #[test]
    fn dismiss_only_hides_this_decembers_invitation() {
        let mut settings = AppSettings::default();
        let date = |year, month| NaiveDate::from_ymd_opt(year, month, 1).unwrap();
        let before = Invitation::read(&settings);
        assert!(!before.visible(date(2026, 11)));
        assert!(before.visible(date(2026, 12)));
        assert!(
            HolidayResponse::Dismiss
                .apply(2026, &mut settings)
                .is_none()
        );
        assert_eq!(settings.light_theme, None);
        assert_eq!(settings.dark_theme, None);
        let saved = serde_json::to_string(&settings).unwrap();
        let after = Invitation::read(&serde_json::from_str(&saved).unwrap());
        assert!(!after.visible(date(2026, 12)));
        assert!(!after.visible(date(2027, 1)));
        assert!(after.visible(date(2027, 12)));
    }

    #[test]
    fn trying_christmas_preserves_the_mode_and_the_other_gallery() {
        for mode in Mode::ALL {
            for (appearance, light, dark) in [
                (
                    Appearance::Light,
                    Preference::ChristmasLight,
                    Preference::Dracula,
                ),
                (
                    Appearance::Dark,
                    Preference::Titanium,
                    Preference::Christmas,
                ),
            ] {
                let mut settings = AppSettings {
                    theme: mode.as_str().into(),
                    light_theme: Some("titanium".into()),
                    dark_theme: Some("dracula".into()),
                    ..Default::default()
                };
                let saved = HolidayResponse::Try(appearance)
                    .apply(2026, &mut settings)
                    .unwrap();
                assert_eq!(saved, Selection::read(&settings));
                assert_eq!(saved.mode, mode);
                assert_eq!(saved.selected(Appearance::Light), light);
                assert_eq!(saved.selected(Appearance::Dark), dark);
                assert!(
                    !Invitation::read(&settings)
                        .visible(NaiveDate::from_ymd_opt(2027, 12, 1).unwrap())
                );
            }
        }
    }
}
