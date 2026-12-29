//! The invitation is seasonal. The two palettes themselves are always available.
use super::{ChatScreen, theme};
use crate::settings::AppSettings;
use chrono::{Datelike, NaiveDate};
use gpui::{Context, EventEmitter};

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
                || selection.selected(theme::Appearance::Dark) == theme::Preference::Christmas,
        }
    }

    pub(super) fn visible(self, today: NaiveDate) -> bool {
        today.month() == 12 && self.answered != Some(today.year()) && !self.selected
    }
}

impl ChatScreen {
    pub(crate) fn sync_invitation(&mut self, settings: &AppSettings, cx: &mut Context<Self>) {
        self.invitation = Invitation::read(settings);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use theme::{Appearance, Mode, Preference, Selection};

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
