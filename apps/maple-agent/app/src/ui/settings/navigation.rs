//! Stable-ID application Vim navigation for Settings.
//!
//! The settings screen owns this projection because its visible controls are
//! dynamic (shortcut filtering, integrations, tools, MCP servers, and ACP
//! examples).
//! Selecting a row is side-effect free; Enter delegates to the same existing
//! method as its pointer control.

use crate::ui::i18n::UiText;
use gpui::{Context, Focusable, IntoElement, StatefulInteractiveElement, Window, div, prelude::*};

#[cfg(feature = "acp")]
use super::DeveloperTab;
use super::account::AccountTarget;
#[cfg(feature = "acp")]
use super::acp::AcpTarget;
use super::api_keys::ApiKeysTarget;
use super::billing::BillingTarget;
#[cfg(feature = "proxy")]
use super::local_api::LocalApiTarget;
use super::{
    Section, SettingMenu, SettingsScreen, integration_can_setup, integration_can_toggle,
    integration_is_visible,
};
use crate::ui::application_vim::{self, CountOutcome, CountState, SpatialDirection};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SettingsRegion {
    Navigation,
    Pane,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GeneralTarget {
    Language,
    SteerActiveRunMessages,
    Notifications,
    PasswordNotificationDetails,
    ComposerVim,
    ApplicationVim,
    Voice,
    SpeechSpeed,
    CommandLine,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AppearanceTarget {
    /// Change (or Done) beside the current theme: opens or folds the grid.
    ThemeToggle,
    /// A theme in the grid.
    Theme(crate::ui::theme::Preference),
    /// Upgrade for a Max theme whose preview is open.
    FinishUpgrade,
    ReduceMotion,
    ChatFont,
    ChatSize,
    ToolDetails,
    ToolSummaries,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AboutTarget {
    CopyDetails,
    ShowLog,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum SettingsTarget {
    General(GeneralTarget),
    Appearance(AppearanceTarget),
    About(AboutTarget),
    #[cfg(feature = "acp")]
    DeveloperTab(DeveloperTab),
    Account(AccountTarget),
    Billing(BillingTarget),
    ApiKeys(ApiKeysTarget),
    #[cfg(feature = "proxy")]
    LocalApi(LocalApiTarget),
    #[cfg(feature = "acp")]
    Acp(AcpTarget),
    Shortcut(String),
    /// The one refresh control on pages that fetch remote state: the icon in
    /// the page header.
    PageRefresh,
    PromptEditor,
    PromptSave,
    PromptClear,
    Integration(String),
    IntegrationSetup(String),
    Tool(String),
    McpAdd,
    McpServer(String),
    McpCatalog(String),
    /// A tile on the Popular apps strip; distinct from the same app's
    /// catalog card so cursor motion resolves to one element.
    McpFeatured(String),
    /// "See all" on the Popular apps strip.
    McpCatalogSeeAll,
}

#[derive(Clone, Debug)]
pub(super) struct SettingsApplicationVimState {
    pub(super) region: SettingsRegion,
    pub(super) section: Section,
    pub(super) target: Option<SettingsTarget>,
    count: CountState,
}

impl SettingsApplicationVimState {
    pub(super) fn new(section: Section) -> Self {
        Self {
            region: SettingsRegion::Navigation,
            section,
            target: None,
            count: CountState::default(),
        }
    }
}

impl SettingsScreen {
    pub(super) fn application_vim_context(&self) -> &'static str {
        if self.settings.application_vim_enabled {
            "Settings ApplicationVim"
        } else {
            "Settings"
        }
    }

    pub(super) fn set_application_vim_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let mut inputs = vec![
            self.sidebar_filter.clone(),
            self.prompt_editor.clone(),
            self.shortcut_search.clone(),
            self.catalog_search.clone(),
        ];
        inputs.extend(self.account.inputs());
        inputs.push(self.advanced.confirmation.clone());
        inputs.push(self.api_keys.name.clone());
        inputs.push(self.billing.credits.custom.clone());
        #[cfg(feature = "proxy")]
        inputs.push(self.local_api.port.clone());
        if let Some(editor) = &self.mcp_editor {
            inputs.extend([
                editor.name.clone(),
                editor.description.clone(),
                editor.target.clone(),
                editor.environment.clone(),
                editor.headers.clone(),
            ]);
        }
        if let Some(prompt) = &self.mcp_address {
            inputs.push(prompt.input.clone());
        }
        for input in inputs {
            input.update(cx, |input, cx| {
                input.set_application_vim_enabled(enabled, cx)
            });
        }
        if self.settings.application_vim_enabled == enabled {
            return;
        }
        self.edit_setting(
            move |settings| settings.application_vim_enabled = enabled,
            cx,
        );
        self.application_vim.count.clear();
        if enabled {
            self.application_vim.region = SettingsRegion::Navigation;
            self.application_vim.section = self.section;
            self.reconcile_application_vim_target();
            self.application_focus_pending = true;
        } else {
            // Keep the always-mounted focus proxy, but release every semantic
            // target that exists only for Application Vim.
            self.application_vim = SettingsApplicationVimState::new(self.section);
        }
        cx.notify();
    }

    /// A dialog drawn over the whole Settings screen is open. Nothing under
    /// it, the sidebar included, takes Application Vim keys until it closes.
    pub(super) fn dialog_open(&self) -> bool {
        self.mcp_editor.is_some()
            || self.mcp_address.is_some()
            || self.advanced.erase
            || self.advanced.form.is_some()
            || self.account.delete != super::account::DeleteFlow::Idle
    }

    pub(super) fn visible_application_targets(&self) -> Vec<SettingsTarget> {
        // The server dialog covers the page; its fields take the keyboard
        // themselves, so nothing underneath is a target while it is open.
        if self.account.delete != super::account::DeleteFlow::Idle {
            return self.delete_dialog_targets();
        }
        if self.advanced.erase {
            use super::account::AccountTarget;
            return [
                AccountTarget::EraseWord,
                AccountTarget::EraseCancel,
                AccountTarget::EraseConfirm,
            ]
            .into_iter()
            .map(SettingsTarget::Account)
            .collect();
        }
        if self.dialog_open() {
            return Vec::new();
        }
        match self.section {
            Section::General => [
                GeneralTarget::Language,
                GeneralTarget::SteerActiveRunMessages,
                GeneralTarget::Notifications,
                GeneralTarget::PasswordNotificationDetails,
                GeneralTarget::ComposerVim,
                GeneralTarget::ApplicationVim,
                GeneralTarget::Voice,
                GeneralTarget::SpeechSpeed,
            ]
            .into_iter()
            .map(SettingsTarget::General)
            .chain([
                SettingsTarget::PromptEditor,
                SettingsTarget::PromptClear,
                SettingsTarget::PromptSave,
            ])
            .chain(
                self.command_line_action()
                    .map(|_| SettingsTarget::General(GeneralTarget::CommandLine)),
            )
            .collect(),
            Section::Appearance => {
                let mut targets = vec![AppearanceTarget::ThemeToggle];
                if self.theme_picker_open {
                    targets.extend(
                        self.theme_tiles
                            .iter()
                            .copied()
                            .map(AppearanceTarget::Theme),
                    );
                    // Upgrade joins only while it is on screen.
                    if self.finish_upgrade_shown() {
                        targets.push(AppearanceTarget::FinishUpgrade);
                    }
                }
                targets.extend([
                    AppearanceTarget::ReduceMotion,
                    AppearanceTarget::ChatFont,
                    AppearanceTarget::ChatSize,
                    AppearanceTarget::ToolDetails,
                    AppearanceTarget::ToolSummaries,
                ]);
                targets
                    .into_iter()
                    .map(SettingsTarget::Appearance)
                    .collect()
            }
            Section::Account => self.account_targets(),
            Section::Usage => self.usage_targets(),
            Section::Billing => self.billing_targets(),
            Section::Api => {
                #[cfg(feature = "acp")]
                {
                    let mut targets = Vec::new();
                    if self.developer_tab == DeveloperTab::Api {
                        targets.push(SettingsTarget::PageRefresh);
                    }
                    targets.extend([
                        SettingsTarget::DeveloperTab(DeveloperTab::Api),
                        SettingsTarget::DeveloperTab(DeveloperTab::Acp),
                    ]);
                    targets.extend(match self.developer_tab {
                        DeveloperTab::Api => self.api_targets(),
                        DeveloperTab::Acp => self.acp_targets(),
                    });
                    targets
                }
                #[cfg(not(feature = "acp"))]
                {
                    let mut targets = vec![SettingsTarget::PageRefresh];
                    targets.extend(self.api_targets());
                    targets
                }
            }
            Section::Shortcuts => self
                .shortcut_list_cache
                .visible_indices
                .iter()
                .filter_map(|&index| self.shortcut_snapshot.rows.get(index))
                .map(|row| SettingsTarget::Shortcut(row.slot_id.clone()))
                .collect(),
            Section::Integrations => {
                // Display order: the Popular apps strip, built-ins, connected
                // servers, then the add row. The directory is the Apps page.
                let mut targets: Vec<SettingsTarget> = Vec::new();
                if !self.catalog_featured.is_empty() {
                    targets.push(SettingsTarget::McpCatalogSeeAll);
                    targets.extend(
                        self.catalog_featured
                            .iter()
                            .map(|entry| SettingsTarget::McpFeatured(entry.id.clone())),
                    );
                }
                targets.extend(
                    self.integrations
                        .as_deref()
                        .unwrap_or_default()
                        .iter()
                        .filter(|integration| integration_is_visible(integration))
                        .flat_map(|integration| {
                            [
                                integration_can_setup(integration).then(|| {
                                    SettingsTarget::IntegrationSetup(integration.id.clone())
                                }),
                                integration_can_toggle(integration)
                                    .then(|| SettingsTarget::Integration(integration.id.clone())),
                            ]
                            .into_iter()
                            .flatten()
                        }),
                );
                targets.extend(
                    self.mcp_servers
                        .as_deref()
                        .unwrap_or_default()
                        .iter()
                        .map(|server| SettingsTarget::McpServer(server.name.clone())),
                );
                targets.push(SettingsTarget::McpAdd);
                targets
            }
            Section::Apps => {
                // Display order: Popular, then the directory by category (or
                // the flat list of matches while searching).
                let mut targets: Vec<SettingsTarget> = Vec::new();
                if self.catalog_query.is_empty() {
                    targets.extend(
                        self.catalog_featured
                            .iter()
                            .map(|entry| SettingsTarget::McpFeatured(entry.id.clone())),
                    );
                }
                targets.extend(
                    self.catalog_display_order()
                        .into_iter()
                        .map(|entry| SettingsTarget::McpCatalog(entry.id.clone())),
                );
                targets
            }
            Section::Tools => self.tool_targets(),
            Section::About => vec![
                SettingsTarget::About(AboutTarget::CopyDetails),
                SettingsTarget::About(AboutTarget::ShowLog),
            ],
            Section::Remote => Vec::new(),
        }
    }

    /// Re-derive the Application Vim target after the visible controls
    /// changed. Data loads call this from background tasks, so it must not
    /// move a sidebar cursor the user has parked on another section: only the
    /// pane region is bound to the selected section.
    pub(super) fn reconcile_application_vim_target(&mut self) {
        if !self.settings.application_vim_enabled {
            return;
        }
        if self.application_vim.region == SettingsRegion::Pane {
            self.application_vim.section = self.section;
        }
        let targets = self.visible_application_targets();
        if self
            .application_vim
            .target
            .as_ref()
            .is_some_and(|selected| targets.contains(selected))
        {
            return;
        }
        let target = targets.first().cloned();
        if self.application_vim.target != target {
            self.application_vim.target = target;
            if self.application_vim.region == SettingsRegion::Pane {
                self.application_reveal_pending = true;
            }
        }
    }

    pub(super) fn application_vim_selects_section(&self, section: Section) -> bool {
        self.settings.application_vim_enabled
            && self.application_vim.region == SettingsRegion::Navigation
            && self.application_vim.section == section
    }

    pub(super) fn application_vim_selects_target(&self, target: &SettingsTarget) -> bool {
        self.settings.application_vim_enabled
            && self.application_vim.region == SettingsRegion::Pane
            && self.application_vim.target.as_ref() == Some(target)
    }

    pub(super) fn application_target(
        &self,
        target: impl FnOnce() -> SettingsTarget,
        child: impl IntoElement,
    ) -> gpui::AnyElement {
        if !self.settings.application_vim_enabled {
            return child.into_any_element();
        }
        let target = target();
        let selected = self.application_vim_selects_target(&target);
        let id = gpui::SharedString::from(format!("settings-application-{target:?}"));
        div()
            .id(id)
            .when(selected, |row| {
                row.rounded(crate::ui::theme::RADIUS_SM)
                    .border_l_2()
                    .border_color(gpui::rgb(crate::ui::theme::accent_ink()))
                    // A dialog's controls are not in the page: revealing
                    // one would scroll the page behind the dialog.
                    .when(!self.dialog_open(), |row| {
                        row.anchor_scroll(Some(self.application_anchor.clone()))
                    })
            })
            .child(child)
            .into_any_element()
    }

    fn move_application_selection(
        &mut self,
        direction: isize,
        count: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.application_vim.region {
            SettingsRegion::Navigation => {
                let sections = self.visible_sections();
                if sections.is_empty() {
                    return;
                }
                let current = sections
                    .iter()
                    .position(|section| *section == self.application_vim.section)
                    .unwrap_or(0);
                let index = stepped_index(Some(current), sections.len(), direction, count);
                let next = sections[index];
                self.application_vim.section = next;
            }
            SettingsRegion::Pane => {
                let targets = self.visible_application_targets();
                if targets.is_empty() {
                    return;
                }
                let current = self
                    .application_vim
                    .target
                    .as_ref()
                    .and_then(|selected| targets.iter().position(|target| target == selected));
                let index = stepped_index(current, targets.len(), direction, count);
                self.application_vim.target = Some(targets[index].clone());
                self.application_reveal_pending = true;
            }
        }
        cx.notify();
    }

    fn select_application_edge(
        &mut self,
        first: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.application_vim.region {
            SettingsRegion::Navigation => {
                let sections = self.visible_sections();
                if sections.is_empty() {
                    return;
                }
                let next = if first {
                    sections[0]
                } else {
                    sections[sections.len() - 1]
                };
                self.application_vim.section = next;
            }
            SettingsRegion::Pane => {
                let targets = self.visible_application_targets();
                self.application_vim.target = if first {
                    targets.first().cloned()
                } else {
                    targets.last().cloned()
                };
                self.application_reveal_pending = true;
            }
        }
        cx.notify();
    }

    fn move_application_region(
        &mut self,
        direction: SpatialDirection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match (self.application_vim.region, direction) {
            (SettingsRegion::Navigation, SpatialDirection::Right) => {
                if self.section != self.application_vim.section {
                    self.select_section(self.application_vim.section, cx);
                }
                self.application_vim.region = SettingsRegion::Pane;
                self.reconcile_application_vim_target();
                self.application_reveal_pending = true;
            }
            (SettingsRegion::Pane, SpatialDirection::Left) => {
                self.application_vim.region = SettingsRegion::Navigation;
                self.application_vim.section = self.section;
            }
            _ => {
                self.shortcut_notice = Some((
                    crate::ui::widgets::Tone::Warning,
                    UiText::key("settings-navigation-no-region"),
                ));
                cx.notify();
                return false;
            }
        }
        cx.notify();
        true
    }

    fn activate_application_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.application_vim.region == SettingsRegion::Navigation {
            let section = self.application_vim.section;
            self.select_section(section, cx);
            self.application_vim.region = SettingsRegion::Pane;
            self.reconcile_application_vim_target();
            self.application_reveal_pending = true;
            return;
        }
        let target = self.application_vim.target.clone();
        if target
            .as_ref()
            .is_some_and(|target| !self.visible_application_targets().contains(target))
        {
            // A dialog or a reload hid the target since it was selected.
            return;
        }
        match target {
            Some(SettingsTarget::General(target)) => self.activate_general_target(target, cx),
            Some(SettingsTarget::Appearance(target)) => self.activate_appearance_target(target, cx),
            Some(SettingsTarget::About(target)) => self.activate_about_target(target, cx),
            #[cfg(feature = "acp")]
            Some(SettingsTarget::DeveloperTab(tab)) => self.select_developer_tab(tab, cx),
            Some(SettingsTarget::Account(target)) => {
                self.activate_account_target(target, window, cx)
            }
            Some(SettingsTarget::Billing(target)) => {
                self.activate_billing_target(target, window, cx)
            }
            Some(SettingsTarget::ApiKeys(target)) => {
                self.activate_api_keys_target(target, window, cx)
            }
            #[cfg(feature = "proxy")]
            Some(SettingsTarget::LocalApi(target)) => {
                self.activate_local_api_target(target, window, cx)
            }
            #[cfg(feature = "acp")]
            Some(SettingsTarget::Acp(target)) => self.activate_acp_target(target, cx),
            Some(SettingsTarget::Shortcut(slot_id)) => self.begin_shortcut_recording(slot_id, cx),
            Some(SettingsTarget::PromptEditor) => {
                let handle = self.prompt_editor.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            }
            Some(SettingsTarget::PromptSave) => self.save_prompt(cx),
            Some(SettingsTarget::PromptClear) => self.clear_prompt(cx),
            Some(SettingsTarget::Integration(id)) => self.toggle_integration(&id, cx),
            Some(SettingsTarget::IntegrationSetup(id)) => self.setup_integration(&id, cx),
            Some(SettingsTarget::Tool(id)) => self.toggle_tool(&id, cx),
            Some(SettingsTarget::McpAdd) => self.open_mcp_editor(None, cx),
            Some(SettingsTarget::McpServer(name)) => self.edit_mcp_server(&name, cx),
            Some(SettingsTarget::McpCatalog(id) | SettingsTarget::McpFeatured(id)) => {
                self.connect_catalog_entry(&id, cx)
            }
            Some(SettingsTarget::McpCatalogSeeAll) => self.open_apps_directory(cx),
            Some(SettingsTarget::PageRefresh) => self.refresh_page(cx),
            None => {}
        }
    }

    fn activate_general_target(&mut self, target: GeneralTarget, cx: &mut Context<Self>) {
        match target {
            GeneralTarget::Language => self.toggle_setting_menu(SettingMenu::Language, cx),
            GeneralTarget::SteerActiveRunMessages => self.toggle_steer_active_run_messages(cx),
            GeneralTarget::Notifications => self.toggle_desktop_notifications(cx),
            GeneralTarget::PasswordNotificationDetails => {
                self.toggle_password_notification_details(cx);
            }
            GeneralTarget::ComposerVim => self.toggle_composer_vim(cx),
            GeneralTarget::ApplicationVim => {
                let enabled = !self.settings.application_vim_enabled;
                self.set_application_vim_enabled(enabled, cx);
            }
            GeneralTarget::Voice => self.toggle_setting_menu(SettingMenu::Voice, cx),
            GeneralTarget::SpeechSpeed => self.toggle_setting_menu(SettingMenu::SpeechSpeed, cx),
            GeneralTarget::CommandLine => self.run_command_line_action(cx),
        }
    }

    fn activate_appearance_target(&mut self, target: AppearanceTarget, cx: &mut Context<Self>) {
        match target {
            AppearanceTarget::ThemeToggle => self.toggle_theme_picker(cx),
            AppearanceTarget::Theme(preference) => self.choose_finish(preference, cx),
            AppearanceTarget::FinishUpgrade => self.upgrade_for_finish(cx),
            AppearanceTarget::ReduceMotion => self.toggle_reduce_motion(cx),
            AppearanceTarget::ChatFont => self.toggle_setting_menu(SettingMenu::ChatFont, cx),
            AppearanceTarget::ChatSize => self.toggle_setting_menu(SettingMenu::ChatSize, cx),
            AppearanceTarget::ToolDetails => self.toggle_tool_details(cx),
            AppearanceTarget::ToolSummaries => self.toggle_tool_summaries(cx),
        }
    }

    fn activate_about_target(&mut self, target: AboutTarget, cx: &mut Context<Self>) {
        match target {
            AboutTarget::CopyDetails => self.copy_diagnostic_details(cx),
            AboutTarget::ShowLog => self.show_diagnostic_log(cx),
        }
    }

    fn search_application_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.section != Section::Shortcuts {
            self.select_section(Section::Shortcuts, cx);
        }
        let handle = self.shortcut_search.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    fn application_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // An open dropdown closes first. It normally has focus and closes
        // on its own Escape binding; this covers one that has not taken
        // focus yet.
        if self.popup.close(cx) {
            return;
        }
        if self.mcp_editor.is_some() {
            self.close_mcp_editor(cx);
            return;
        }
        if self.mcp_address.is_some() {
            self.close_mcp_address(cx);
            return;
        }
        if self.account.delete != super::account::DeleteFlow::Idle {
            self.dismiss_delete_dialog(cx);
            return;
        }
        if self.advanced.erase {
            self.close_erase_dialog(cx);
            return;
        }
        if self.advanced.form.is_some() {
            self.dismiss_password_form(cx);
            return;
        }
        if self.application_text_input_focused(window, cx) {
            window.focus(&self.application_focus, cx);
            cx.notify();
            return;
        }
        if self.shortcut_recorder.is_some() {
            self.stop_shortcut_recording();
            cx.notify();
            return;
        }
        if self.put_away_theme_grid(window, cx) {
            return;
        }
        self.go_back(cx);
    }

    /// Escape without Application Vim: a dropdown, a dialog, a text field
    /// or a shortcut being recorded keeps it; otherwise it puts away the
    /// Theme row's details, then its grid. Whether it was used.
    pub(super) fn plain_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.popup.open_key().is_some()
            || self.dialog_open()
            || self.shortcut_recorder.is_some()
            || self.application_text_input_focused(window, cx)
        {
            return false;
        }
        self.put_away_theme_grid(window, cx)
    }

    fn application_text_input_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        let focused = window.focused(cx);
        let mut inputs = vec![
            &self.sidebar_filter,
            &self.prompt_editor,
            &self.shortcut_search,
        ];
        if self.section == Section::Api {
            inputs.push(&self.api_keys.name);
            #[cfg(feature = "proxy")]
            inputs.push(&self.local_api.port);
        }
        if let Some(editor) = &self.mcp_editor {
            inputs.extend([
                &editor.name,
                &editor.description,
                &editor.target,
                &editor.environment,
                &editor.headers,
            ]);
        }
        if let Some(prompt) = &self.mcp_address {
            inputs.push(&prompt.input);
        }
        if self.advanced.erase {
            inputs.push(&self.advanced.confirmation);
        }
        inputs
            .into_iter()
            .any(|input| Some(input.read(cx).focus_handle(cx)) == focused)
    }

    fn execute_application_vim(
        &mut self,
        command: SettingsApplicationCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.settings.application_vim_enabled {
            return;
        }
        if self.dialog_open() {
            // The dialog covers the sidebar and the filter: keys stay on the
            // dialog's own controls, and Escape closes it.
            if matches!(
                command,
                SettingsApplicationCommand::MoveRegion(_) | SettingsApplicationCommand::Search
            ) {
                self.application_vim.count.clear();
                return;
            }
            if self.application_vim.region == SettingsRegion::Navigation {
                self.application_vim.region = SettingsRegion::Pane;
                self.reconcile_application_vim_target();
            }
        }
        match command {
            SettingsApplicationCommand::Next | SettingsApplicationCommand::Previous => {
                let count = self.application_vim.count.take();
                self.move_application_selection(
                    match command {
                        SettingsApplicationCommand::Next => 1,
                        _ => -1,
                    },
                    count,
                    window,
                    cx,
                );
            }
            SettingsApplicationCommand::First | SettingsApplicationCommand::Last => {
                self.application_vim.count.clear();
                self.select_application_edge(
                    matches!(command, SettingsApplicationCommand::First),
                    window,
                    cx,
                );
            }
            SettingsApplicationCommand::Activate => {
                self.application_vim.count.clear();
                self.activate_application_selection(window, cx);
            }
            SettingsApplicationCommand::Search => {
                self.application_vim.count.clear();
                self.search_application_settings(window, cx);
            }
            SettingsApplicationCommand::Escape => {
                self.application_vim.count.clear();
                self.application_escape(window, cx);
            }
            SettingsApplicationCommand::MoveRegion(direction) => {
                let count = self.application_vim.count.take();
                for _ in 0..count {
                    if !self.move_application_region(direction, window, cx) {
                        break;
                    }
                }
            }
            SettingsApplicationCommand::Unavailable => {
                self.application_vim.count.clear();
                self.shortcut_notice = Some((
                    crate::ui::widgets::Tone::Warning,
                    UiText::key("settings-navigation-unavailable"),
                ));
                cx.notify();
            }
        }
    }

    pub(super) fn app_vim_count(
        &mut self,
        action: &application_vim::CountDigit,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.application_vim.count.push(action.digit),
            CountOutcome::Capped(_)
        ) {
            self.shortcut_notice = Some((
                crate::ui::widgets::Tone::Warning,
                UiText::key("settings-navigation-count-limit"),
            ));
        }
        cx.notify();
    }
}

#[derive(Clone, Copy)]
enum SettingsApplicationCommand {
    Next,
    Previous,
    First,
    Last,
    Activate,
    Search,
    Escape,
    MoveRegion(SpatialDirection),
    Unavailable,
}

macro_rules! adapter {
    ($method:ident, $action:ty, $command:expr) => {
        impl SettingsScreen {
            pub(super) fn $method(
                &mut self,
                _: &$action,
                window: &mut Window,
                cx: &mut Context<Self>,
            ) {
                self.execute_application_vim($command, window, cx);
            }
        }
    };
}

adapter!(
    app_vim_next,
    application_vim::Next,
    SettingsApplicationCommand::Next
);
adapter!(
    app_vim_previous,
    application_vim::Previous,
    SettingsApplicationCommand::Previous
);
adapter!(
    app_vim_first,
    application_vim::First,
    SettingsApplicationCommand::First
);
adapter!(
    app_vim_last,
    application_vim::Last,
    SettingsApplicationCommand::Last
);
adapter!(
    app_vim_activate,
    application_vim::Activate,
    SettingsApplicationCommand::Activate
);
adapter!(
    app_vim_search,
    application_vim::Search,
    SettingsApplicationCommand::Search
);
adapter!(
    app_vim_escape,
    application_vim::Escape,
    SettingsApplicationCommand::Escape
);
adapter!(
    app_vim_collapse,
    application_vim::Collapse,
    SettingsApplicationCommand::Unavailable
);
adapter!(
    app_vim_expand,
    application_vim::Expand,
    SettingsApplicationCommand::Unavailable
);
adapter!(
    app_vim_copy,
    application_vim::CopyTarget,
    SettingsApplicationCommand::Unavailable
);
adapter!(
    app_vim_composer,
    application_vim::FocusComposer,
    SettingsApplicationCommand::Unavailable
);
adapter!(
    app_vim_newest_assistant,
    application_vim::NewestAssistant,
    SettingsApplicationCommand::Unavailable
);
adapter!(
    app_vim_next_assistant,
    application_vim::NextAssistant,
    SettingsApplicationCommand::Unavailable
);
adapter!(
    app_vim_previous_assistant,
    application_vim::PreviousAssistant,
    SettingsApplicationCommand::Unavailable
);
adapter!(
    app_vim_next_annotation,
    application_vim::NextAnnotation,
    SettingsApplicationCommand::Unavailable
);
adapter!(
    app_vim_previous_annotation,
    application_vim::PreviousAnnotation,
    SettingsApplicationCommand::Unavailable
);

impl SettingsScreen {
    pub(super) fn app_vim_move_region(
        &mut self,
        action: &application_vim::MoveRegion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.execute_application_vim(
            SettingsApplicationCommand::MoveRegion(action.direction),
            window,
            cx,
        );
    }
}

fn stepped_index(current: Option<usize>, len: usize, direction: isize, count: usize) -> usize {
    debug_assert!(len > 0);
    match current {
        Some(start) if direction > 0 => start.saturating_add(count).min(len - 1),
        Some(start) => start.saturating_sub(count),
        None if direction > 0 => count.saturating_sub(1).min(len - 1),
        None => len.saturating_sub(count.max(1)),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SettingsClosed, option_id};
    use super::*;
    use gpui::{AppContext, Context, Entity, IntoElement, Render, TestAppContext, Window, div, px};

    #[test]
    fn counted_settings_navigation_clamps() {
        assert_eq!(stepped_index(Some(2), 6, 1, 20), 5);
        assert_eq!(stepped_index(Some(4), 6, -1, 20), 0);
    }

    #[gpui::test]
    fn integration_targets_follow_the_visible_control_order(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let backend = std::sync::Arc::new(
            crate::backend::AgentBackend::for_test("http://127.0.0.1:9".to_string(), String::new())
                .expect("backend"),
        );
        let settings = cx.new(|cx| {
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
                Section::Integrations,
                cx,
            )
        });

        settings.update(cx, |this, _cx| {
            this.integrations = Some(vec![
                maple_agent::agent::AgentIntegration {
                    id: "cua-driver".to_string(),
                    name: "Computer use".to_string(),
                    description: String::new(),
                    availability: maple_agent::agent::AgentIntegrationAvailability::Available,
                    version: None,
                    enabled_for_new_tasks: true,
                    detail: None,
                    permissions: Some(
                        maple_agent::agent::AgentIntegrationPermissions::default()
                            .with(
                                maple_agent::agent::AgentIntegrationPermissionKind::Accessibility,
                                false,
                            )
                            .with(
                                maple_agent::agent::AgentIntegrationPermissionKind::ScreenRecording,
                                false,
                            ),
                    ),
                    setup_available: true,
                    backend: Some(maple_agent::agent::AgentIntegrationBackend::Embedded),
                },
                // An undetected integration contributes no focus target.
                maple_agent::agent::AgentIntegration {
                    id: "not-ready".to_string(),
                    name: "Not ready".to_string(),
                    description: String::new(),
                    availability: maple_agent::agent::AgentIntegrationAvailability::NotDetected,
                    version: None,
                    enabled_for_new_tasks: false,
                    detail: None,
                    permissions: None,
                    setup_available: false,
                    backend: None,
                },
            ]);
            this.mcp_servers = Some(vec![maple_agent::store::records::McpDefinition {
                key: "custom".to_string(),
                name: "custom".to_string(),
                description: String::new(),
                enabled: true,
                timeout_seconds: 300,
                target: maple_agent::store::records::McpTarget::Stdio {
                    command: "custom-mcp".to_string(),
                },
                environment: Vec::new(),
                headers: Vec::new(),
            }]);

            assert_eq!(
                this.visible_application_targets(),
                std::iter::once(SettingsTarget::McpCatalogSeeAll)
                    .chain(
                        this.catalog_featured
                            .iter()
                            .map(|entry| SettingsTarget::McpFeatured(entry.id.clone()))
                    )
                    .chain([
                        SettingsTarget::IntegrationSetup("cua-driver".to_string()),
                        SettingsTarget::Integration("cua-driver".to_string()),
                        SettingsTarget::McpServer("custom".to_string()),
                        SettingsTarget::McpAdd,
                    ])
                    .collect::<Vec<_>>()
            );

            // The Apps page: Popular, then every category in catalog order.
            this.section = Section::Apps;
            assert_eq!(
                this.visible_application_targets(),
                this.catalog_featured
                    .iter()
                    .map(|entry| SettingsTarget::McpFeatured(entry.id.clone()))
                    .chain(
                        this.catalog_display_order()
                            .into_iter()
                            .map(|entry| SettingsTarget::McpCatalog(entry.id.clone()))
                    )
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                this.catalog_display_order().len(),
                maple_agent::agent::mcp_catalog().len()
            );
        });
    }

    /// The strip and the directory list the same apps under different
    /// targets, so `j` from the first catalog card must land on the second
    /// card, not resolve to the strip tile and jump back up.
    #[gpui::test]
    fn featured_strip_drops_connected_apps_and_keeps_catalog_motion_linear(
        cx: &mut TestAppContext,
    ) {
        let (settings, cx) = dropdown_window(cx, true);
        settings.update(cx, |this, cx| {
            this.select_section(Section::Integrations, cx);
            let notion = maple_agent::agent::mcp_catalog()
                .iter()
                .find(|entry| entry.id == "notion")
                .expect("notion in catalog");
            this.mcp_servers = Some(vec![maple_agent::store::records::McpDefinition {
                key: maple_agent::agent::AgentMcpServer::key_for_name(&notion.name),
                name: notion.name.clone(),
                description: String::new(),
                enabled: true,
                timeout_seconds: 300,
                target: maple_agent::store::records::McpTarget::Stdio {
                    command: "notion-mcp".to_string(),
                },
                environment: Vec::new(),
                headers: Vec::new(),
            }]);
            this.refresh_catalog();

            let featured: Vec<&str> = this
                .catalog_featured
                .iter()
                .map(|entry| entry.id.as_str())
                .collect();
            assert_eq!(
                featured,
                ["stripe", "cloudflare", "vercel", "dropbox"],
                "connected apps leave the strip and nothing backfills"
            );
            assert!(
                !this
                    .catalog_visible
                    .iter()
                    .any(|entry| entry.id == "notion"),
                "connected apps leave the directory too"
            );
        });

        // On the Apps page, start from a directory row whose app is also in
        // Popular: a shared target would resolve to the Popular row and jump
        // back up.
        cx.update(|window, app| {
            settings.update(app, |this, cx| {
                this.section = Section::Apps;
                let order = this.catalog_display_order();
                let index = order
                    .iter()
                    .position(|entry| this.catalog_featured.iter().any(|f| f.id == entry.id))
                    .expect("a featured app is in the directory");
                let start = order[index].id.clone();
                let next = order[index + 1].id.clone();
                this.application_vim.region = SettingsRegion::Pane;
                this.application_vim.target = Some(SettingsTarget::McpCatalog(start));
                this.move_application_selection(1, 1, window, cx);
                assert_eq!(
                    this.application_vim.target,
                    Some(SettingsTarget::McpCatalog(next))
                );
            });
        });

        // No parking here: the test backend's server list would land and
        // replace the connected Notion above.
        settings.update(cx, |this, cx| {
            this.section = Section::Integrations;
            this.catalog_query = "git".to_string();
            this.refresh_catalog();
            assert!(this.catalog_visible.len() < maple_agent::agent::mcp_catalog().len() - 1);
            this.open_apps_directory(cx);
            assert_eq!(this.section, Section::Apps);
            assert!(this.catalog_query.is_empty());
            assert_eq!(
                this.catalog_visible.len(),
                maple_agent::agent::mcp_catalog().len() - 1,
                "See all shows every app that is not connected"
            );
        });
    }

    #[gpui::test]
    fn tool_rows_are_targets_and_enter_switches_one(cx: &mut TestAppContext) {
        let (settings, cx) = dropdown_window(cx, true);
        let switch =
            |id: &str, enabled: bool, available: bool| maple_agent::agent::AgentToolSwitch {
                id: id.to_string(),
                enabled,
                enabled_by_default: enabled,
                available,
            };
        cx.update(|window, app| {
            settings.update(app, |this, cx| {
                this.select_section(Section::Tools, cx);
                this.tools.switches = Some(vec![
                    switch("read", true, true),
                    // A tool this computer cannot offer has no row.
                    switch("python", false, false),
                    switch("grep", false, true),
                ]);
                assert_eq!(
                    this.visible_application_targets(),
                    [
                        SettingsTarget::Tool("read".to_string()),
                        SettingsTarget::Tool("grep".to_string()),
                    ]
                );
                this.application_vim.region = SettingsRegion::Pane;
                this.application_vim.target = Some(SettingsTarget::Tool("grep".to_string()));
                this.execute_application_vim(SettingsApplicationCommand::Activate, window, cx);
                assert!(
                    this.tools.saving.contains("grep"),
                    "Enter switches the row, as a click does"
                );
            })
        });
    }

    #[gpui::test]
    fn application_vim_off_keeps_settings_projection_empty(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let backend = std::sync::Arc::new(
            crate::backend::AgentBackend::for_test("http://127.0.0.1:9".to_string(), String::new())
                .expect("backend"),
        );
        let settings = cx.new(|cx| {
            SettingsScreen::new(
                backend.clone(),
                backend,
                "user".to_string(),
                crate::settings::AppSettings {
                    application_vim_enabled: false,
                    ..Default::default()
                },
                crate::shortcuts::ShortcutSnapshot {
                    generation: 1,
                    rows: vec![crate::shortcuts::ShortcutRow {
                        slot_id: "application_vim.search".to_string(),
                        label: "Application Vim search".to_string(),
                        category: "Application Vim".to_string(),
                        context: Some(crate::ui::application_vim::ROOT_CONTEXT.to_string()),
                        default_sequence: "/".to_string(),
                        current_sequence: Some("/".to_string()),
                        modified: false,
                        conflicts: Vec::new(),
                    }],
                    last_error: None,
                    compatibility_warning: None,
                },
                Section::Shortcuts,
                cx,
            )
        });

        settings.update(cx, |this, _cx| {
            this.shortcut_query = "application vim".to_string();
            this.rebuild_shortcut_list_cache();
            assert_eq!(this.shortcut_list_cache.visible_indices, vec![0]);

            // The guard is defensive as well as call-site based: ordinary
            // Settings filtering cannot populate the disabled projection.
            this.reconcile_application_vim_target();
            assert_eq!(this.application_vim.target, None);
            assert!(!this.application_reveal_pending);

            let target_built = std::cell::Cell::new(false);
            let _element = this.application_target(
                || {
                    target_built.set(true);
                    SettingsTarget::Shortcut("unused".to_string())
                },
                div(),
            );
            assert!(
                !target_built.get(),
                "disabled rows must not allocate semantic targets"
            );
        });
    }

    #[gpui::test]
    fn settings_reveal_waits_for_the_selected_row_render(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        struct SettingsHost {
            settings: Entity<SettingsScreen>,
        }
        impl Render for SettingsHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().w(px(1200.)).h(px(800.)).child(self.settings.clone())
            }
        }

        let backend = std::sync::Arc::new(
            crate::backend::AgentBackend::for_test("http://127.0.0.1:9".to_string(), String::new())
                .expect("backend"),
        );
        let settings = cx.new(|cx| {
            SettingsScreen::new(
                backend.clone(),
                backend,
                "user".to_string(),
                crate::settings::AppSettings {
                    application_vim_enabled: true,
                    ..Default::default()
                },
                crate::shortcuts::ShortcutSnapshot {
                    generation: 1,
                    rows: Vec::new(),
                    last_error: None,
                    compatibility_warning: None,
                },
                Section::General,
                cx,
            )
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| SettingsHost {
            settings: settings.clone(),
        });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));

        cx.update(|window, app| {
            settings.update(app, |this, cx| {
                assert!(this.move_application_region(SpatialDirection::Right, window, cx));
                assert_eq!(this.application_vim.region, SettingsRegion::Pane);
                assert!(
                    this.application_reveal_pending,
                    "entering the pane defers reveal until its selected row is rendered"
                );

                // General starts at Language: the web switch moved to Tools,
                // and theme has its own page.
                assert_eq!(
                    this.visible_application_targets().first(),
                    Some(&SettingsTarget::General(GeneralTarget::Language))
                );
                this.move_application_selection(1, 1, window, cx);
                assert_eq!(
                    this.application_vim.target,
                    Some(SettingsTarget::General(
                        GeneralTarget::SteerActiveRunMessages
                    ))
                );
                this.move_application_selection(1, 1, window, cx);
                assert_eq!(
                    this.application_vim.target,
                    Some(SettingsTarget::General(GeneralTarget::Notifications))
                );
                assert!(
                    this.application_reveal_pending,
                    "j/k must hand the new target to the next render before scrolling"
                );
            });
        });
    }

    #[gpui::test]
    fn disabling_application_vim_keeps_settings_focus_attached(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        struct SettingsHost {
            settings: Entity<SettingsScreen>,
        }
        impl Render for SettingsHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().w(px(1200.)).h(px(800.)).child(self.settings.clone())
            }
        }

        let backend = std::sync::Arc::new(
            crate::backend::AgentBackend::for_test("http://127.0.0.1:9".to_string(), String::new())
                .expect("backend"),
        );
        let settings = cx.new(|cx| {
            SettingsScreen::new(
                backend.clone(),
                backend,
                "user".to_string(),
                crate::settings::AppSettings {
                    application_vim_enabled: true,
                    ..Default::default()
                },
                crate::shortcuts::ShortcutSnapshot {
                    generation: 1,
                    rows: Vec::new(),
                    last_error: None,
                    compatibility_warning: None,
                },
                Section::General,
                cx,
            )
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| SettingsHost {
            settings: settings.clone(),
        });
        let window_size = gpui::size(px(1200.), px(800.));
        cx.simulate_resize(window_size);

        cx.update(|window, app| {
            let settings = settings.read(app);
            assert_eq!(
                window.focused(app),
                Some(settings.application_focus.clone())
            );
            assert!(
                window
                    .context_stack()
                    .iter()
                    .any(|context| context.contains("ApplicationVim"))
            );
        });

        settings.update(cx, |this, cx| {
            // Exercise the render transition directly without persisting a
            // setting from this test process.
            this.settings.application_vim_enabled = false;
            cx.notify();
        });
        cx.simulate_resize(window_size);

        cx.update(|window, app| {
            let settings = settings.read(app);
            assert_eq!(
                window.focused(app),
                Some(settings.application_focus.clone())
            );
            let contexts = window.context_stack();
            assert!(contexts.iter().any(|context| context.contains("Settings")));
            assert!(
                contexts
                    .iter()
                    .all(|context| !context.contains("ApplicationVim"))
            );
        });
    }

    struct DropdownHost {
        settings: Entity<SettingsScreen>,
    }
    impl Render for DropdownHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(1200.))
                .h(px(800.))
                .flex()
                .flex_col()
                .child(self.settings.clone())
        }
    }

    fn dropdown_screen(cx: &mut TestAppContext, application_vim: bool) -> Entity<SettingsScreen> {
        cx.executor().allow_parking();
        let backend = std::sync::Arc::new(
            crate::backend::AgentBackend::for_test("http://127.0.0.1:9".to_string(), String::new())
                .expect("backend"),
        );
        cx.new(|cx| {
            let mut screen = SettingsScreen::new(
                backend.clone(),
                backend,
                "user".to_string(),
                crate::settings::AppSettings {
                    application_vim_enabled: application_vim,
                    ..Default::default()
                },
                crate::shortcuts::ShortcutSnapshot {
                    generation: 1,
                    rows: Vec::new(),
                    last_error: None,
                    compatibility_warning: None,
                },
                Section::General,
                cx,
            );
            // Positional navigation tests use the ordinary layout even in December.
            screen.theme_tiles = &crate::ui::settings::finishes::TILES;
            screen
        })
    }

    /// Settings in an active window with the shipped key bindings, so a
    /// dropdown takes the keyboard.
    fn dropdown_window(
        cx: &mut TestAppContext,
        application_vim: bool,
    ) -> (Entity<SettingsScreen>, &mut gpui::VisualTestContext) {
        cx.update(crate::desktop::register_key_bindings);
        let settings = dropdown_screen(cx, application_vim);
        let (_host, cx) = cx.add_window_view(|_window, _cx| DropdownHost {
            settings: settings.clone(),
        });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        (settings, cx)
    }

    /// The General pane starts at Appearance: there is no "Default
    /// permission mode" row because the composer's strip remembers the
    /// mode, and no web row because Settings → Tools has the web switch.
    #[gpui::test]
    fn general_settings_have_no_permission_row(cx: &mut TestAppContext) {
        let (settings, cx) = dropdown_window(cx, true);
        assert!(
            cx.debug_bounds("setting-value-default-permission-mode")
                .is_none()
        );
        assert!(
            cx.debug_bounds("setting-value-language").is_some(),
            "the other General rows still render"
        );
        settings.update(cx, |this, _| {
            assert_eq!(
                this.visible_application_targets().first(),
                Some(&SettingsTarget::General(GeneralTarget::Language))
            );
        });
    }

    /// The content area below the title bar bounds the pane: General is
    /// taller than the window, so the pane has a scroll range and a wheel
    /// over it moves its content.
    #[gpui::test]
    fn the_pane_scrolls_below_the_title_bar(cx: &mut TestAppContext) {
        let (settings, cx) = dropdown_window(cx, false);
        let content = cx
            .debug_bounds("settings-content")
            .expect("settings content");
        let range = settings.update(cx, |this, _| this.pane_scroll.max_offset().y);
        assert!(range > px(0.), "General overflows its content area");
        cx.simulate_event(gpui::ScrollEvent {
            // In the pane's gutter, so no row takes the wheel.
            position: gpui::point(content.left() + px(8.), content.center().y),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-200.))),
            ..Default::default()
        });
        cx.run_until_parked();
        let offset = settings.update(cx, |this, _| this.pane_scroll.offset().y);
        assert!(offset < px(0.), "the wheel scrolls the pane");
    }

    /// Sign out lives in Account only, so it must not wait for the account:
    /// while the profile loads, or after it fails to, the session can still
    /// end from Settings.
    #[gpui::test]
    fn account_offers_sign_out_before_the_account_loads(cx: &mut TestAppContext) {
        let (settings, cx) = dropdown_window(cx, false);
        settings.update(cx, |this, cx| this.select_section(Section::Account, cx));
        cx.run_until_parked();
        assert!(settings.update(cx, |this, _| this.account.info.is_none()));
        assert!(
            cx.debug_bounds("account-sign-out").is_some(),
            "while loading"
        );
        settings.update(cx, |this, cx| {
            this.account.load_error = Some("offline".into());
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("account-sign-out").is_some(),
            "after a failed load"
        );
    }

    #[gpui::test]
    fn account_sessions_section_renders_active_controls_and_auth_expired_banner(
        cx: &mut TestAppContext,
    ) {
        let (settings, cx) = dropdown_window(cx, false);
        settings.update(cx, |this, cx| {
            this.select_section(Section::Account, cx);
            this.account.info = Some(crate::backend::MapleAccount {
                user_id: "user-1".into(),
                email: Some("user@example.com".into()),
                name: None,
                email_verified: true,
                login_method: crate::backend::MapleLoginMethod::Email,
                created_at: "2025-01-01T00:00:00Z".into(),
            });
            let now = chrono::Utc::now().timestamp();
            this.sessions.set_sessions(
                vec![
                    crate::backend::MapleAccountSession {
                        session_id: "current-work".into(),
                        category: "user".into(),
                        is_current: true,
                        is_active: Some(true),
                        client_app: Some("work".into()),
                        device_name: None,
                        host_public_key: None,
                        approved_at: now - 3600,
                        last_refreshed_at: now - 60,
                        inactivity_expires_at: now + 86_400,
                        absolute_expires_at: None,
                        revoked_at: None,
                        revocation_reason: None,
                    },
                    crate::backend::MapleAccountSession {
                        session_id: "other-chat".into(),
                        category: "user".into(),
                        is_current: false,
                        is_active: Some(true),
                        client_app: Some("chat".into()),
                        device_name: None,
                        host_public_key: None,
                        approved_at: now - 7200,
                        last_refreshed_at: now - 120,
                        inactivity_expires_at: now + 86_400,
                        absolute_expires_at: None,
                        revoked_at: None,
                        revocation_reason: None,
                    },
                    crate::backend::MapleAccountSession {
                        session_id: "host-1".into(),
                        category: "managed_work_host".into(),
                        is_current: false,
                        is_active: Some(true),
                        client_app: Some("managed_work_host".into()),
                        device_name: Some("Sandbox VM".into()),
                        host_public_key: Some("a".repeat(64)),
                        approved_at: now - 7200,
                        last_refreshed_at: now - 180,
                        inactivity_expires_at: now + 86_400,
                        absolute_expires_at: Some(now + 172_800),
                        revoked_at: None,
                        revocation_reason: None,
                    },
                    crate::backend::MapleAccountSession {
                        session_id: "ended-1".into(),
                        category: "user".into(),
                        is_current: false,
                        is_active: Some(false),
                        client_app: Some("proxy".into()),
                        device_name: None,
                        host_public_key: None,
                        approved_at: now - 9000,
                        last_refreshed_at: now - 8000,
                        inactivity_expires_at: now + 86_400,
                        absolute_expires_at: None,
                        revoked_at: Some(now - 500),
                        revocation_reason: Some("logout".into()),
                    },
                ],
                &this.messages,
            );
            cx.notify();
        });
        cx.run_until_parked();

        assert!(cx.debug_bounds("account-sessions-refresh").is_some());
        assert!(
            cx.debug_bounds("account-session-revoke-other-chat")
                .is_some()
        );
        assert!(cx.debug_bounds("account-session-revoke-host-1").is_some());
        assert!(
            cx.debug_bounds("account-session-revoke-current-work")
                .is_none(),
            "current session must not expose a self-revoke button"
        );
        assert!(
            cx.debug_bounds("account-sessions-include-managed-hosts")
                .is_some()
        );
        assert!(cx.debug_bounds("account-sessions-revoke-others").is_some());
        assert!(cx.debug_bounds("account-sessions-ended-toggle").is_some());
        assert!(cx.debug_bounds("session-category-host-1").is_some());
        assert!(cx.debug_bounds("session-current-current-work").is_some());

        // Application Vim exposes every Sessions interactive control in display order.
        settings.read_with(cx, |this, _| {
            let targets = this.account_targets();
            assert!(targets.contains(&SettingsTarget::Account(AccountTarget::SessionsRefresh)));
            assert!(
                targets.contains(&SettingsTarget::Account(AccountTarget::SessionRevoke(
                    "other-chat".into()
                )))
            );
            assert!(
                targets.contains(&SettingsTarget::Account(AccountTarget::SessionRevoke(
                    "host-1".into()
                )))
            );
            assert!(targets.contains(&SettingsTarget::Account(
                AccountTarget::SessionsIncludeManagedHosts
            )));
            assert!(targets.contains(&SettingsTarget::Account(
                AccountTarget::SessionsRevokeOthers
            )));
            assert!(targets.contains(&SettingsTarget::Account(AccountTarget::SessionsEndedToggle)));
        });

        // Two-step inline confirm: first revoke enters confirm state with Cancel button & Vim target.
        settings.update(cx, |this, cx| {
            this.revoke_account_session("other-chat".into(), cx);
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("account-session-cancel-revoke-other-chat")
                .is_some()
        );
        settings.read_with(cx, |this, _| {
            assert_eq!(
                this.sessions.confirm_revoke_id.as_deref(),
                Some("other-chat")
            );
            assert!(this.sessions.revoking_id.is_none());
            assert!(this.account_targets().contains(&SettingsTarget::Account(
                AccountTarget::SessionCancelRevoke("other-chat".into())
            )));
        });

        // Switching to Revoke Others cancels single-session confirm and shows Cancel + Confirm.
        settings.update(cx, |this, cx| {
            this.revoke_other_account_sessions(cx);
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("account-session-cancel-revoke-other-chat")
                .is_none()
        );
        assert!(
            cx.debug_bounds("account-sessions-cancel-revoke-others")
                .is_some()
        );
        settings.read_with(cx, |this, _| {
            assert!(this.sessions.confirm_revoke_id.is_none());
            assert!(this.sessions.confirm_revoke_others);
            assert!(!this.sessions.revoking_others);
            assert!(this.account_targets().contains(&SettingsTarget::Account(
                AccountTarget::SessionsCancelRevokeOthers
            )));
        });
        settings.update(cx, |this, cx| {
            this.cancel_revoke_other_account_sessions(cx);
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("account-sessions-cancel-revoke-others")
                .is_none()
        );

        // Simulating a remote 401 revocation shows the re-sign-in prompt without crashing,
        // both when profile info is loaded AND when account.info is None (initial 401 load).
        settings.update(cx, |this, cx| {
            this.sessions.auth_rejected = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("account-sessions-sign-in-again").is_some());

        settings.update(cx, |this, cx| {
            this.account.info = None;
            this.account.auth_rejected = true;
            this.sessions.auth_rejected = false;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("account-sessions-sign-in-again").is_some(),
            "401 session-expired banner must remain reachable even when account.info is None"
        );
        settings.read_with(cx, |this, _| {
            assert!(
                this.account_targets()
                    .contains(&SettingsTarget::Account(AccountTarget::SessionsSignInAgain))
            );
        });

        // Legacy pre-M1 caller (active sessions present, none marked is_current)
        // renders the revoke-others card with explicit self-sign-out warning copy.
        settings.update(cx, |this, cx| {
            this.account.info = Some(crate::backend::MapleAccount {
                user_id: "user-1".into(),
                email: Some("user@example.com".into()),
                name: None,
                email_verified: true,
                login_method: crate::backend::MapleLoginMethod::Email,
                created_at: "2025-01-01T00:00:00Z".into(),
            });
            this.account.auth_rejected = false;
            this.sessions.auth_rejected = false;
            let now = chrono::Utc::now().timestamp();
            this.sessions.set_sessions(
                vec![crate::backend::MapleAccountSession {
                    session_id: "other-chat".into(),
                    category: "user".into(),
                    is_current: false,
                    is_active: Some(true),
                    client_app: Some("chat".into()),
                    device_name: None,
                    host_public_key: None,
                    approved_at: now - 7200,
                    last_refreshed_at: now - 120,
                    inactivity_expires_at: now + 86_400,
                    absolute_expires_at: None,
                    revoked_at: None,
                    revocation_reason: None,
                }],
                &this.messages,
            );
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("account-sessions-revoke-others").is_some());
        settings.read_with(cx, |this, _| {
            assert!(!this.sessions.has_current_session());
            assert_eq!(
                this.sessions.revoke_others_button_label().as_ref(),
                "Sign out all devices (including this one)"
            );
        });
    }

    #[gpui::test]
    fn spanish_general_preserves_controls_and_saved_values(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let _localization = crate::ui::i18n::TestLocalizationGuard::enable();
        crate::ui::i18n::initialize_saved_preference(Some("es"));
        let (settings, cx) = dropdown_window(cx, true);
        cx.run_until_parked();
        assert!(cx.debug_bounds("setting-value-language").is_some());
        settings.update(cx, |this, cx| {
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("setting-appearance-toggle").is_some());
        assert!(cx.debug_bounds("setting-value-text-size").is_some());
        settings.update(cx, |this, cx| {
            assert_eq!(this.menu_value(SettingMenu::ChatFont), "Sistema");
            let voices = this.menu_options(SettingMenu::Voice);
            assert_eq!(voices.len(), crate::settings::TTS_VOICES.len());
            assert_eq!(voices[8].label, "Con acento español — Femenina");
            this.pick_setting_option(SettingMenu::Voice, 8, cx);
            assert_eq!(this.settings.tts_voice, "es_female");
            assert_eq!(this.menu_value(SettingMenu::Voice), voices[8].label);
            this.choose_theme(crate::ui::theme::Preference::Dark, cx);
            assert_eq!(this.settings.theme, "dark");
            assert_eq!(Section::General.id(), "General");
            assert_eq!(Section::Account.label().as_ref(), "Cuenta y seguridad");
        });
    }

    #[gpui::test]
    fn live_language_switch_preserves_forms_and_rebuilds_spanish_shortcut_search(
        cx: &mut TestAppContext,
    ) {
        let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
        crate::ui::i18n::apply_preference(Some("en"));
        let (settings, cx) = dropdown_window(cx, false);
        settings.update(cx, |this, cx| {
            this.prompt_editor
                .update(cx, |input, cx| input.set_text("Keep my instructions", cx));
            this.api_keys
                .name
                .update(cx, |input, cx| input.set_text("My editor", cx));
            this.prompt_notice = Some(UiText::key(
                "settings-settings-saved-new-tasks-use-these-instructions",
            ));
            this.shortcut_snapshot.rows = vec![crate::shortcuts::ShortcutRow {
                slot_id: "chat.new_task".into(),
                label: "New task".into(),
                category: "Chat".into(),
                context: Some("Chat".into()),
                default_sequence: "secondary-n".into(),
                current_sequence: Some("secondary-n".into()),
                modified: false,
                conflicts: vec![],
            }];
            this.shortcut_search
                .update(cx, |input, cx| input.set_text("nueva", cx));
        });
        cx.run_until_parked();
        for (locale, visible) in [("es", 1), ("en", 0), ("es", 1)] {
            cx.update(|_, cx| {
                crate::ui::i18n::apply_preference(Some(locale));
                cx.refresh_windows();
            });
            cx.run_until_parked();
            settings.update(cx, |this, cx| {
                assert_eq!(this.prompt_editor.read(cx).text(), "Keep my instructions");
                assert_eq!(this.api_keys.name.read(cx).text(), "My editor");
                assert_eq!(this.shortcut_list_cache.visible_indices.len(), visible);
                assert_eq!(this.shortcut_snapshot.rows[0].slot_id, "chat.new_task");
                assert_eq!(
                    this.shortcut_snapshot.rows[0].current_sequence.as_deref(),
                    Some("secondary-n")
                );
                assert!(
                    this.prompt_notice
                        .as_ref()
                        .unwrap()
                        .resolve()
                        .starts_with(if locale == "es" { "Guardado" } else { "Saved" })
                );
            });
        }
    }

    #[gpui::test]
    fn dropdown_rows_select_highlight_and_close(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let (settings, cx) = dropdown_window(cx, false);
        // Opening highlights the saved voice.
        settings.update(cx, |this, cx| {
            this.toggle_setting_menu(SettingMenu::Voice, cx)
        });
        cx.run_until_parked();
        let saved = settings.update(cx, |this, _| {
            assert_eq!(this.popup.open_key(), Some(&SettingMenu::Voice));
            this.menu_options(SettingMenu::Voice)
                .iter()
                .position(|option| option.current)
                .expect("the saved voice is one of the options")
        });
        assert_eq!(
            settings.update(cx, |this, _| this.popup.highlighted().cloned()),
            Some(option_id(SettingMenu::Voice, saved).into())
        );

        // Down advances one option, wrapping; Enter picks it and closes.
        cx.simulate_keystrokes("down");
        let picked = (saved + 1) % crate::settings::TTS_VOICES.len();
        assert_eq!(
            settings.update(cx, |this, _| this.popup.highlighted().cloned()),
            Some(option_id(SettingMenu::Voice, picked).into())
        );
        cx.simulate_keystrokes("enter");
        settings.update(cx, |this, cx| {
            assert_eq!(this.popup.open_key(), None, "picking closes the dropdown");
            assert_eq!(
                this.settings.tts_voice,
                crate::settings::TTS_VOICES[picked].0,
                "the picked voice becomes the setting"
            );

            // Opening another row replaces the open one.
            this.toggle_setting_menu(SettingMenu::Voice, cx);
            this.toggle_setting_menu(SettingMenu::Language, cx);
            assert_eq!(this.popup.open_key(), Some(&SettingMenu::Language));
        });
    }

    /// Issue #997: a second press on the value button closes its dropdown.
    #[gpui::test]
    fn a_second_press_on_a_dropdown_closes_it(cx: &mut TestAppContext) {
        let (settings, cx) = dropdown_window(cx, false);
        for open in [Some(SettingMenu::Language), None] {
            let bounds = cx
                .debug_bounds("setting-value-language")
                .expect("the language value button renders");
            cx.simulate_click(bounds.center(), gpui::Modifiers::default());
            assert_eq!(
                settings.update(cx, |this, _| this.popup.open_key().copied()),
                open
            );
        }
    }

    #[gpui::test]
    fn vim_activation_opens_picks_and_escapes_the_dropdown(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let (settings, cx) = dropdown_window(cx, true);
        let highlighted = |cx: &mut gpui::VisualTestContext| {
            settings.update(cx, |this, _| this.popup.highlighted().cloned())
        };
        let speed = |index| Some(option_id(SettingMenu::SpeechSpeed, index).into());
        // Enter on the speech-speed row opens its dropdown.
        cx.update(|window, app| {
            settings.update(app, |this, cx| {
                this.application_vim.region = SettingsRegion::Pane;
                this.application_vim.target =
                    Some(SettingsTarget::General(GeneralTarget::SpeechSpeed));
                this.execute_application_vim(SettingsApplicationCommand::Activate, window, cx);
                assert_eq!(this.popup.open_key(), Some(&SettingMenu::SpeechSpeed));
            })
        });
        cx.run_until_parked();

        // The menu has the keyboard: j, G, and g g move its highlight, not
        // the row selection.
        let before = highlighted(cx);
        cx.simulate_keystrokes("j");
        assert_ne!(highlighted(cx), before);
        cx.simulate_keystrokes("G");
        assert_eq!(
            highlighted(cx),
            speed(crate::settings::TTS_SPEEDS.len() - 1)
        );
        cx.simulate_keystrokes("g g j");
        assert_eq!(highlighted(cx), speed(1));
        assert_eq!(
            settings.update(cx, |this, _| this.application_vim.target.clone()),
            Some(SettingsTarget::General(GeneralTarget::SpeechSpeed)),
            "the row selection must not move while the menu is open"
        );

        // Enter picks the highlighted option and closes the menu.
        cx.simulate_keystrokes("enter");
        settings.update(cx, |this, _| {
            assert_eq!(this.popup.open_key(), None);
            let expected = crate::settings::TTS_SPEEDS[1];
            assert!((this.settings.tts_speed - expected).abs() < 0.01);
        });

        // Escape while a menu is open closes it instead of leaving
        // Settings.
        settings.update(cx, |this, cx| {
            this.toggle_setting_menu(SettingMenu::Voice, cx)
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        assert_eq!(
            settings.update(cx, |this, _| this.popup.open_key().copied()),
            None
        );
    }

    #[gpui::test]
    fn language_dropdown_supports_pointer_and_keyboard_selection(cx: &mut TestAppContext) {
        let _localization = crate::ui::i18n::TestLocalizationGuard::enable();
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        for expected in [Some("en"), Some("es"), Some("de"), Some("ko"), None] {
            let button = cx
                .debug_bounds("setting-value-language")
                .expect("language selector");
            cx.simulate_click(button.center(), gpui::Modifiers::default());
            cx.simulate_keystrokes("down enter");
            settings.update(cx, |this, _| {
                assert_eq!(this.settings.locale.as_deref(), expected);
                assert_eq!(
                    crate::ui::i18n::tr("settings-language").as_ref(),
                    match expected {
                        Some("es") => "Idioma",
                        Some("de") => "Sprache",
                        Some("ko") => "언어",
                        _ => "Language",
                    }
                );
                assert_eq!(this.popup.open_key(), None);
            });
        }
        crate::settings::discard_decrypted_cache();
    }

    #[gpui::test]
    fn picking_from_the_dropdown_persists_in_reopened_store(cx: &mut TestAppContext) {
        let _localization = crate::ui::i18n::TestLocalizationGuard::enable();
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let root = tempfile::tempdir().unwrap();
        let paths = maple_agent::store::StorePaths::new(root.path());
        let store = std::sync::Arc::new(maple_agent::store::Store::open(paths.clone()).unwrap());
        crate::settings::install_test_store(store.clone());
        let settings = dropdown_screen(cx, false);
        let (_host, cx) = cx.add_window_view(|_window, _cx| DropdownHost {
            settings: settings.clone(),
        });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));

        settings.update(cx, |this, cx| {
            this.choose_theme(crate::ui::theme::Preference::Light, cx);
            this.toggle_setting_menu(SettingMenu::Language, cx);
            this.pick_setting_option(SettingMenu::Language, 3, cx);
        });
        crate::settings::update_settings_and_wait(|_| {});
        // Detach the writer's Arc and discard its cached value before closing
        // the database. The assertion must read the independently reopened
        // authoritative store, even when the in-memory cache disagrees.
        crate::settings::discard_decrypted_cache();
        assert_ne!(crate::settings::load_settings().theme, "light");
        store.close().unwrap();
        drop(store);
        let reopened = maple_agent::store::Store::open(paths).unwrap();
        let saved = reopened
            .app_setting("ui")
            .unwrap()
            .expect("saved UI settings");
        assert_eq!(
            saved.get("theme").and_then(serde_json::Value::as_str),
            Some("light"),
            "a dropdown pick must reach the authoritative store"
        );
        assert_eq!(
            saved.get("locale").and_then(serde_json::Value::as_str),
            Some("de")
        );
        reopened.close().unwrap();
        cx.run_until_parked();
    }

    #[gpui::test]
    fn sidebar_filter_narrows_sections_and_handles_empty_matches(cx: &mut TestAppContext) {
        let _localization = crate::ui::i18n::TestLocalizationGuard::enable();
        crate::ui::i18n::apply_preference(Some("en"));
        let (settings, cx) = dropdown_window(cx, true);

        settings.update(cx, |this, cx| {
            assert_eq!(this.visible_sections(), Section::ALL.to_vec());
            this.sidebar_filter
                .update(cx, |input, cx| input.set_text("appearance", cx));
        });
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert_eq!(this.visible_sections(), vec![Section::Appearance]);
            assert_eq!(this.application_vim.section, Section::Appearance);
        });

        // Empty search matches must leave navigation motion safe without panicking.
        settings.update(cx, |this, cx| {
            this.sidebar_filter
                .update(cx, |input, cx| input.set_text("zzzz-unmatched", cx));
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            settings.update(app, |this, cx| {
                assert!(this.visible_sections().is_empty());
                this.move_application_selection(1, 1, window, cx);
                this.select_application_edge(false, window, cx);
            });
        });
    }

    /// Return in the ERASE field reaches the erase without reading the field
    /// back while it handles the key, which would panic.
    #[gpui::test]
    fn enter_in_the_erase_field_checks_the_word(cx: &mut TestAppContext) {
        let (settings, cx) = dropdown_window(cx, false);
        settings.update(cx, |this, cx| {
            this.select_section(Section::Account, cx);
            this.advanced.status = Some(
                serde_json::from_value(serde_json::json!({
                    "state": {"state": "open"},
                    "mode": "plain",
                    "store_id": "current",
                    "password_settings_available": true
                }))
                .expect("store status"),
            );
            this.open_erase_dialog(cx);
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            let field = settings
                .read(app)
                .advanced
                .confirmation
                .read(app)
                .focus_handle(app);
            assert!(field.is_focused(window), "the ERASE field is focused");
        });
        for typed in ["", "ERAS"] {
            settings.update(cx, |this, _| this.advanced.notice = None);
            cx.simulate_input(typed);
            cx.simulate_keystrokes("enter");
            settings.update(cx, |this, cx| {
                assert_eq!(this.advanced.confirmation.read(cx).text(), typed);
                assert!(!this.advanced.busy, "a wrong word erases nothing");
                assert!(
                    this.advanced.notice.is_some(),
                    "and the dialog explains why"
                );
            });
        }
    }

    /// Erasing local data confirms in a dialog: the field is focused, the
    /// destructive button is inert until ERASE is typed, Escape and the
    /// backdrop close it and clear the field, and a busy erase ignores close.
    #[gpui::test]
    fn erase_dialog_focuses_gates_and_closes(cx: &mut TestAppContext) {
        let (settings, cx) = dropdown_window(cx, true);
        settings.update(cx, |this, cx| {
            this.select_section(Section::Account, cx);
            this.advanced.status = Some(
                serde_json::from_value(serde_json::json!({
                    "state": {"state": "open"},
                    "mode": "plain",
                    "store_id": "current",
                    "password_settings_available": true
                }))
                .expect("store status"),
            );
            assert!(this.advanced.available());
            this.open_erase_dialog(cx);
            assert!(this.advanced.erase);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("advanced-erase-dialog").is_some());
        assert!(
            cx.debug_bounds("advanced-erase").is_some(),
            "the row's button renders"
        );
        cx.update(|window, app| {
            settings.update(app, |this, cx| {
                let field = this.advanced.confirmation.read(cx).focus_handle(cx);
                assert!(field.is_focused(window), "the ERASE field is focused");
                this.advanced
                    .confirmation
                    .update(cx, |input, cx| input.set_text("ERAS", cx));
            });
        });
        cx.run_until_parked();
        // A wrong word keeps the erase inert: nothing is sent.
        settings.update(cx, |this, cx| {
            let before = this.advanced.busy;
            this.erase_local_store(cx);
            assert_eq!(
                this.advanced.busy, before,
                "no erase starts on a wrong word"
            );
            assert!(
                this.advanced.notice.is_some(),
                "and the dialog explains why"
            );
        });
        // With Application Vim on the first Escape leaves the field, the
        // second reaches the dialog. Only the dialog's controls are Vim
        // targets, as in the deletion dialog.
        settings.update(cx, |this, _| {
            use super::super::account::AccountTarget;
            assert_eq!(
                this.visible_application_targets(),
                vec![
                    SettingsTarget::Account(AccountTarget::EraseWord),
                    SettingsTarget::Account(AccountTarget::EraseCancel),
                    SettingsTarget::Account(AccountTarget::EraseConfirm),
                ]
            )
        });
        cx.simulate_keystrokes("escape escape");
        cx.run_until_parked();
        settings.update(cx, |this, cx| {
            assert!(!this.advanced.erase, "Escape closes the dialog");
            assert!(this.advanced.confirmation.read(cx).text().is_empty());
            // Busy erases ignore close.
            this.open_erase_dialog(cx);
            this.advanced.busy = true;
            this.close_erase_dialog(cx);
            assert!(this.advanced.erase);
            this.advanced.busy = false;
            this.close_erase_dialog(cx);
            assert!(!this.advanced.erase);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("advanced-erase-dialog").is_none());
    }

    /// The unlock-password form opens as a dialog and dismisses through the
    /// form's own close, which is a no-op while an operation runs.
    #[gpui::test]
    fn password_form_opens_as_a_dialog_and_dismisses_through_the_form(cx: &mut TestAppContext) {
        let (settings, cx) = dropdown_window(cx, false);
        settings.update(cx, |this, cx| {
            this.select_section(Section::Account, cx);
            this.advanced.status = Some(
                serde_json::from_value(serde_json::json!({
                    "state": {"state": "open"},
                    "mode": "plain",
                    "store_id": "current",
                    "password_settings_available": true
                }))
                .expect("store status"),
            );
            this.open_password_form(crate::ui::store_gate::PasswordAction::Set, cx);
            assert!(this.advanced.form.is_some(), "the form opened");
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("advanced-password-dialog").is_some());
        settings.update(cx, |this, cx| {
            this.dismiss_password_form(cx);
        });
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert!(this.advanced.form.is_none(), "an idle form dismisses");
        });
        assert!(cx.debug_bounds("advanced-password-dialog").is_none());
    }

    /// A dialog covers the sidebar too: with Application Vim on, the keys
    /// that leave the field and walk the sidebar neither change the page
    /// under an open dialog nor close it.
    #[gpui::test]
    fn dialogs_keep_application_vim_off_the_sidebar(cx: &mut TestAppContext) {
        use super::super::account::DeleteFlow;
        let (settings, cx) = dropdown_window(cx, true);
        settings.update(cx, |this, cx| {
            this.select_section(Section::Account, cx);
            this.advanced.status = Some(
                serde_json::from_value(serde_json::json!({
                    "state": {"state": "open"},
                    "mode": "plain",
                    "store_id": "current",
                    "password_settings_available": true
                }))
                .expect("store status"),
            );
            // Opened by the pointer while the Vim cursor sat in the sidebar.
            this.application_vim.region = SettingsRegion::Navigation;
            this.application_vim.section = Section::Account;
            this.open_erase_dialog(cx);
        });
        cx.run_until_parked();
        // One Escape leaves the field; the dialog stays.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        // h is refused; j j walks field, Cancel, erase button; Enter on the
        // button without the word erases nothing.
        cx.simulate_keystrokes("h j j enter");
        cx.run_until_parked();
        settings.update(cx, |this, cx| {
            use super::super::account::AccountTarget;
            assert!(this.advanced.erase, "the erase dialog is still open");
            assert!(!this.advanced.busy, "nothing was erased");
            assert_eq!(this.section, Section::Account, "the page did not change");
            assert_eq!(
                this.application_vim.target,
                Some(SettingsTarget::Account(AccountTarget::EraseConfirm))
            );
            assert_eq!(
                this.pane_scroll.offset().y,
                px(0.),
                "the page behind the dialog did not scroll"
            );
            this.close_erase_dialog(cx);
        });
        cx.run_until_parked();

        // The deletion dialog has controls of its own: the cursor moves to
        // them instead of the sidebar.
        cx.update(|window, app| {
            settings.update(app, |this, cx| {
                this.account.delete = DeleteFlow::Acknowledging;
                this.application_vim.region = SettingsRegion::Navigation;
                this.application_vim.section = Section::Account;
                window.focus(&this.application_focus, cx);
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("h k k");
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert_eq!(this.section, Section::Account, "the page did not change");
            assert_ne!(this.account.delete, DeleteFlow::Idle);
            assert_eq!(
                this.application_vim.region,
                SettingsRegion::Pane,
                "the cursor is on the dialog's controls"
            );
        });
    }

    /// The typed word never outlives the dialog, however it closed, and a
    /// running erase holds both its dialog and its page.
    #[gpui::test]
    fn erase_dialog_reopens_empty_and_a_running_erase_keeps_its_page(cx: &mut TestAppContext) {
        let (settings, cx) = dropdown_window(cx, false);
        settings.update(cx, |this, cx| {
            this.select_section(Section::Account, cx);
            this.open_erase_dialog(cx);
            this.advanced
                .confirmation
                .update(cx, |input, cx| input.set_text("ERASE", cx));
            // What a finished erase leaves behind.
            this.advanced.erase = false;
            this.open_erase_dialog(cx);
            assert!(
                this.advanced.confirmation.read(cx).text().is_empty(),
                "a reopened dialog starts with an empty field"
            );

            this.section_history.push(Section::Usage);
            this.advanced.busy = true;
            this.select_section(Section::General, cx);
            this.go_back(cx);
            assert_eq!(this.section, Section::Account);
            assert!(this.advanced.erase, "the dialog stays while it runs");
            assert_eq!(
                this.section_history,
                vec![Section::Usage],
                "a refused Back keeps the way back"
            );
            this.advanced.busy = false;
            this.go_back(cx);
            assert_eq!(this.section, Section::Usage);
        });
    }

    /// Account deletion runs in a dialog: it focuses the acknowledgement
    /// field, Escape and the backdrop cancel it before a code is emailed but
    /// not after, and while it is open Vim sees only its controls.
    #[gpui::test]
    fn delete_account_dialog_focuses_scopes_and_guards_the_code_step(cx: &mut TestAppContext) {
        use super::super::account::{AccountTarget, DeleteFlow};
        let (settings, cx) = dropdown_window(cx, true);
        settings.update(cx, |this, cx| {
            this.select_section(Section::Account, cx);
            this.account.info = Some(crate::backend::MapleAccount {
                user_id: "u".into(),
                email: Some("a@b.c".into()),
                name: None,
                email_verified: true,
                login_method: crate::backend::MapleLoginMethod::Email,
                created_at: String::new(),
            });
            assert!(
                this.visible_application_targets()
                    .contains(&SettingsTarget::Account(AccountTarget::DeleteStart)),
                "the quiet row is reachable"
            );
            this.begin_account_deletion(cx);
            assert_eq!(
                this.visible_application_targets(),
                vec![
                    SettingsTarget::Account(AccountTarget::DeleteAcknowledge),
                    SettingsTarget::Account(AccountTarget::DeleteCancel),
                    SettingsTarget::Account(AccountTarget::DeleteRequestCode),
                ],
                "only the dialog's controls while it is open"
            );
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("account-delete-dialog").is_some());
        cx.update(|window, app| {
            settings.update(app, |this, cx| {
                let ack = this.account.delete_ack.read(cx).focus_handle(cx);
                assert!(
                    ack.is_focused(window),
                    "the acknowledgement field is focused"
                );
                this.account
                    .delete_ack
                    .update(cx, |input, cx| input.set_text("DEL", cx));
            });
        });

        // Escape before a code is emailed cancels and clears the field. With
        // Application Vim on, the first Escape leaves the text field (as in
        // every Settings field); the second reaches the dialog.
        cx.simulate_keystrokes("escape escape");
        cx.run_until_parked();
        settings.update(cx, |this, cx| {
            assert_eq!(this.account.delete, DeleteFlow::Idle);
            assert!(this.account.delete_ack.read(cx).text().is_empty());
        });
        assert!(cx.debug_bounds("account-delete-dialog").is_none());

        // After the code is emailed, a light dismissal keeps the flow; only
        // Cancel ends it. A busy flow ignores both.
        settings.update(cx, |this, cx| {
            this.account.delete = DeleteFlow::CodeSent {
                secret: "s".to_string(),
            };
            this.dismiss_delete_dialog(cx);
            assert!(matches!(this.account.delete, DeleteFlow::CodeSent { .. }));
            this.account.delete_busy = true;
            this.cancel_account_deletion(cx);
            assert!(matches!(this.account.delete, DeleteFlow::CodeSent { .. }));
            this.account.delete_busy = false;
            this.cancel_account_deletion(cx);
            assert_eq!(this.account.delete, DeleteFlow::Idle);
        });
    }

    /// Back unwinds in-app links (See all apps, Manage plan) before it closes
    /// Settings; a sidebar choice resets that.
    #[gpui::test]
    fn back_returns_to_the_page_an_in_app_link_left(cx: &mut TestAppContext) {
        let (settings, cx) = dropdown_window(cx, false);
        let closed = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = closed.clone();
        cx.update(|_, app| {
            app.subscribe(&settings, move |_, _: &SettingsClosed, _| {
                seen.set(seen.get() + 1)
            })
            .detach();
        });
        settings.update(cx, |this, cx| {
            this.select_section(Section::Integrations, cx);
            this.open_apps_directory(cx);
            assert_eq!(this.section, Section::Apps);
            this.go_back(cx);
            assert_eq!(
                this.section,
                Section::Integrations,
                "Back returns to Integrations"
            );
            assert_eq!(closed.get(), 0, "Settings stays open");

            this.navigate_to(Section::Billing, cx);
            this.navigate_to(Section::Billing, cx);
            assert_eq!(
                this.section_history,
                vec![Section::Integrations],
                "no duplicate entry"
            );
            this.navigate_to(Section::Apps, cx);
            assert_eq!(
                this.section_history,
                vec![Section::Integrations, Section::Billing],
                "a second hop keeps the first"
            );
            this.go_back(cx);
            this.go_back(cx);
            assert_eq!(this.section, Section::Integrations);
            this.select_section(Section::General, cx);
            assert!(
                this.section_history.is_empty(),
                "a sidebar choice resets history"
            );
            this.go_back(cx);
        });
        cx.run_until_parked();
        assert_eq!(closed.get(), 1, "with nothing to unwind, Back closes");
    }

    /// Coming back from a portal or checkout tab refetches billing while the
    /// handoff is recent; otherwise activation does nothing.
    #[gpui::test]
    fn window_activation_refetches_billing_only_after_a_recent_handoff(cx: &mut TestAppContext) {
        let (settings, cx) = dropdown_window(cx, false);
        cx.run_until_parked();

        // No handoff: nothing is fetched.
        settings.update(cx, |this, cx| {
            let before = this.billing.loads;
            this.billing.awaiting_browser = None;
            this.on_window_activated(cx);
            assert_eq!(this.billing.loads, before);
        });

        // A stale handoff is dropped without a fetch.
        settings.update(cx, |this, cx| {
            this.billing.awaiting_browser =
                Some(std::time::Instant::now() - SettingsScreen::BROWSER_HANDOFF_WINDOW * 2);
            let before = this.billing.loads;
            this.on_window_activated(cx);
            assert!(this.billing.awaiting_browser.is_none());
            assert_eq!(this.billing.loads, before);
        });

        // A recent handoff fetches, keeps the notice, and stays armed for the
        // next return.
        settings.update(cx, |this, cx| {
            this.billing.awaiting_browser = Some(std::time::Instant::now());
            this.billing.notice = Some(crate::ui::i18n::UiText::from("opened"));
            let before = this.billing.loads;
            this.on_window_activated(cx);
            assert_eq!(this.billing.loads, before + 1, "a billing fetch ran");
            assert!(this.billing.notice.is_some(), "the handoff notice stays");
            assert!(this.billing.awaiting_browser.is_some());
        });
    }

    /// Background loads (billing, profile, keys…) re-reconcile the Vim
    /// target when they land. That must not yank a sidebar cursor the user
    /// moved away from the selected section back onto it.
    #[gpui::test]
    fn data_loads_keep_the_sidebar_vim_cursor_where_the_user_left_it(cx: &mut TestAppContext) {
        let (settings, cx) = dropdown_window(cx, true);
        settings.update(cx, |this, _| {
            assert_eq!(this.section, Section::General);
            this.application_vim.region = SettingsRegion::Navigation;
            this.application_vim.section = Section::Appearance;

            this.reconcile_application_vim_target();
            assert_eq!(this.application_vim.section, Section::Appearance);

            this.application_vim.region = SettingsRegion::Pane;
            this.reconcile_application_vim_target();
            assert_eq!(this.application_vim.section, Section::General);
        });
    }

    #[gpui::test]
    fn appearance_theme_gallery_collapses_by_default_and_switches_on_pointer_and_vim_activation(
        cx: &mut TestAppContext,
    ) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, true);
        cx.update(|_, app| app.set_reduce_motion(true));
        // The Settings header Sign out is removed; Sign out lives only in Account.
        assert!(cx.debug_bounds("settings-sign-out").is_none());

        settings.update(cx, |this, cx| {
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();

        // Collapsed by default: the compact toggle renders without expanding all 12 cards.
        settings.update(cx, |this, _| {
            assert!(!this.theme_picker_open);
        });
        assert!(cx.debug_bounds("setting-appearance-dracula").is_none());
        let toggle = cx
            .debug_bounds("setting-appearance-toggle")
            .expect("Theme picker toggle renders");
        cx.simulate_click(toggle.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert!(this.theme_picker_open);
        });

        let dracula = cx
            .debug_bounds("setting-appearance-dracula")
            .expect("Dracula theme card renders when expanded");
        cx.simulate_click(dracula.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert_eq!(this.settings.theme, "dracula");
            assert_eq!(this.theme, crate::ui::theme::Preference::Dracula);
        });
        // Every held theme is a choice, and wearing one saves its ID.
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Max),
                credits_used: Some(100_000_000.),
                credits_per_usd: Some(1_000.),
            };
            cx.notify();
        });
        cx.run_until_parked();
        for preference in settings.read_with(cx, |this, _| *this.theme_tiles) {
            let slug = preference.as_str();
            let tile = cx
                .debug_bounds(format!("setting-appearance-{slug}").leak())
                .expect("theme card renders");
            cx.simulate_click(tile.center(), gpui::Modifiers::default());
            cx.run_until_parked();
            settings.update(cx, |this, _| {
                assert_eq!(this.settings.theme, slug);
                assert_eq!(this.theme, preference);
                assert_eq!(crate::ui::theme::preference(), preference);
            });
        }
        // A Max theme through Vim.
        cx.update(|window, app| {
            settings.update(app, |this, cx| {
                this.application_vim.region = SettingsRegion::Pane;
                this.application_vim.target = Some(SettingsTarget::Appearance(
                    AppearanceTarget::Theme(crate::ui::theme::Preference::Steel),
                ));
                this.execute_application_vim(SettingsApplicationCommand::Activate, window, cx);
                assert_eq!(this.settings.theme, "steel");
            });
        });

        cx.update(|window, app| {
            settings.update(app, |this, cx| {
                this.application_vim.region = SettingsRegion::Pane;
                this.application_vim.target = Some(SettingsTarget::Appearance(
                    AppearanceTarget::Theme(crate::ui::theme::Preference::Light),
                ));
                this.execute_application_vim(SettingsApplicationCommand::Activate, window, cx);
                assert_eq!(this.settings.theme, "light");
                assert_eq!(this.theme, crate::ui::theme::Preference::Light);
            });
        });
        crate::settings::discard_decrypted_cache();
    }

    /// Press and release one key so GPUI's clickable release activation runs
    /// just as it does for a real keyboard press (`simulate_keystrokes` sends
    /// only key-down).
    fn press_and_release(key: &'static str, cx: &mut gpui::VisualTestContext) {
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        cx.simulate_keystrokes(key);
        cx.update(|window, app| {
            let _ = window.dispatch_event(
                gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
                app,
            );
        });
        cx.run_until_parked();
    }

    /// A full Enter or Space press on Change (key down, then up) opens the
    /// grid once, and another closes it: GPUI's click on release does not
    /// toggle it a second time.
    #[gpui::test]
    fn change_toggles_once_per_key_press(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, app| app.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            settings.update(app, |this, cx| {
                window.focus(&this.theme_toggle_focus, cx);
            });
        });
        cx.run_until_parked();
        press_and_release("enter", cx);
        settings.update(cx, |this, _| assert!(this.theme_picker_open, "Enter opens"));
        press_and_release("space", cx);
        settings.update(cx, |this, _| {
            assert!(!this.theme_picker_open, "Space closes")
        });
        crate::settings::discard_decrypted_cache();
    }

    #[gpui::test]
    fn holiday_tiles_share_one_order_with_keyboard_and_vim(cx: &mut TestAppContext) {
        use crate::ui::settings::finishes::{HOLIDAY_TILES, TILES};
        use crate::ui::theme::Preference;
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, app| app.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.select_section(Section::Appearance, cx);
            this.theme_picker_open = true;
            this.theme_tiles = &HOLIDAY_TILES;
            this.choose_finish(Preference::Titanium, cx);
            assert_eq!(this.grid_state(true, cx).stop, Some(0));
            assert_eq!(this.shown_theme(), Preference::Titanium);
            let targets = this.visible_application_targets();
            let choices: Vec<_> = targets
                .into_iter()
                .filter_map(|target| match target {
                    SettingsTarget::Appearance(AppearanceTarget::Theme(look)) => Some(look),
                    _ => None,
                })
                .collect();
            assert_eq!(choices, HOLIDAY_TILES);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("setting-appearance-titanium").is_none());
        let auto = cx.debug_bounds("setting-appearance-system").unwrap();
        let holiday = cx.debug_bounds("setting-appearance-christmas").unwrap();
        let cloud = cx.debug_bounds("setting-appearance-light").unwrap();
        assert!(auto.right() <= holiday.left() && holiday.right() <= cloud.left());
        cx.simulate_click(auto.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        settings.update(cx, |this, cx| {
            assert_eq!(this.settings.theme, "christmas");
            assert_eq!(this.grid_state(true, cx).stop, Some(1));
            this.theme_tiles = &TILES;
            assert_eq!(this.grid_state(true, cx).stop, Some(0));
            assert_eq!(this.shown_theme(), Preference::Christmas);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("setting-appearance-titanium").is_some());
        assert!(cx.debug_bounds("setting-appearance-christmas").is_none());
        crate::settings::discard_decrypted_cache();
    }

    /// Arrow keys move through the Theme grid as in a radio group: Left and
    /// Right step in reading order, Up and Down keep the column, everything
    /// wraps, focus moves with the selection, and Home and End jump to the
    /// first and last tile.
    #[gpui::test]
    fn appearance_theme_choices_follow_radio_arrow_keys(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Max),
                credits_used: Some(100_000_000.),
                credits_per_usd: Some(1_000.),
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let dark = cx
            .debug_bounds("setting-appearance-dark")
            .expect("Dark theme choice renders");
        cx.simulate_click(dark.center(), gpui::Modifiers::default());
        cx.run_until_parked();

        let position = |id: &str| {
            crate::ui::settings::finishes::TILES
                .iter()
                .position(|tile| tile.as_str() == id)
                .expect("a tile in the grid")
        };
        // Auto, Cloud, Graphite, Mecha / Carbon, Titanium, Dracula, Patina /
        // Steel, Olive, Enamel, Gilded.
        for (keys, expected) in [
            ("right", "mecha"),
            ("down", "patina"),
            ("down", "gilded"),
            ("down", "mecha"),
            ("left", "dark"),
            ("up", "enamel"),
            ("home", "system"),
            ("end", "gilded"),
            ("right", "system"),
            ("left", "gilded"),
            ("up up", "mecha"),
        ] {
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            settings.update(cx, |this, _| {
                assert_eq!(this.settings.theme, expected, "after {keys}");
            });
            cx.update(|window, app| {
                let focused =
                    settings.read(app).theme_card_focus[position(expected)].is_focused(window);
                assert!(focused, "focus follows the selection after {keys}");
            });
        }
        // Modified arrows are left to other bindings.
        cx.simulate_keystrokes("shift-right");
        cx.run_until_parked();
        settings.update(cx, |this, _| assert_eq!(this.settings.theme, "mecha"));
        crate::settings::discard_decrypted_cache();
    }

    /// Settings drawn at a width the test can change, unlike the fixed
    /// [`DropdownHost`].
    struct ResizableHost {
        settings: Entity<SettingsScreen>,
        width: gpui::Pixels,
    }
    impl Render for ResizableHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(self.width)
                .h(px(800.))
                .flex()
                .flex_col()
                .child(self.settings.clone())
        }
    }

    /// The Theme grid fills its row four across: the first thumbnail starts
    /// on the row's left edge, the last of each row ends on its right edge,
    /// every thumbnail is 8:5 and the same width, and a narrower pane keeps
    /// four across with smaller tiles.
    #[gpui::test]
    fn theme_grid_fills_the_row_four_across(cx: &mut TestAppContext) {
        theme_grid_four_across(cx, false);
    }

    /// Application Vim wraps every tile in a target of its own; the grid
    /// still fills its row four across.
    #[gpui::test]
    fn theme_grid_fills_the_row_four_across_under_application_vim(cx: &mut TestAppContext) {
        theme_grid_four_across(cx, true);
    }

    fn theme_grid_four_across(cx: &mut TestAppContext, application_vim: bool) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        cx.update(crate::desktop::register_key_bindings);
        let settings = dropdown_screen(cx, application_vim);
        let (host, cx) = cx.add_window_view(|_window, _cx| ResizableHost {
            settings: settings.clone(),
            width: px(1200.),
        });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        settings.update(cx, |this, cx| {
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let check = |cx: &mut gpui::VisualTestContext| {
            let row = cx.debug_bounds("setting-theme-row").expect("Theme row");
            let thumb = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
                cx.debug_bounds(selector).expect(selector)
            };
            let rows = [
                [
                    "setting-theme-thumb-system",
                    "setting-theme-thumb-light",
                    "setting-theme-thumb-dark",
                    "setting-theme-thumb-mecha",
                ],
                [
                    "setting-theme-thumb-carbon",
                    "setting-theme-thumb-titanium",
                    "setting-theme-thumb-dracula",
                    "setting-theme-thumb-patina",
                ],
                [
                    "setting-theme-thumb-steel",
                    "setting-theme-thumb-olive",
                    "setting-theme-thumb-enamel",
                    "setting-theme-thumb-gilded",
                ],
            ];
            let first = thumb(cx, "setting-theme-thumb-system");
            let width = f32::from(first.size.width);
            for row_slugs in rows {
                let left = thumb(cx, row_slugs[0]);
                let right = thumb(cx, row_slugs[3]);
                assert!(
                    (f32::from(left.left()) - f32::from(row.left())).abs() < 0.5,
                    "{row_slugs:?} starts at {:?}, the row at {:?}",
                    left.left(),
                    row.left()
                );
                assert!(
                    (f32::from(right.right()) - f32::from(row.right())).abs() < 0.5,
                    "{row_slugs:?} ends at {:?}, the row at {:?}",
                    right.right(),
                    row.right()
                );
                for slug in row_slugs {
                    let bounds = thumb(cx, slug);
                    assert!((f32::from(bounds.size.width) - width).abs() < 0.5, "{slug}");
                    assert!(
                        (f32::from(bounds.size.width) / f32::from(bounds.size.height) - 1.6).abs()
                            < 0.02,
                        "{slug} is 8:5"
                    );
                    assert!(
                        (f32::from(bounds.top()) - f32::from(left.top())).abs() < 0.5,
                        "{slug} on its row"
                    );
                }
            }
            assert!(
                (f32::from(first.top()) - f32::from(row.top())).abs() < 0.5,
                "the grid starts at the row's top"
            );
            width
        };
        let wide = check(cx);

        host.update(cx, |host, cx| {
            host.width = px(980.);
            cx.notify();
        });
        cx.run_until_parked();
        let narrow = check(cx);
        assert!(narrow < wide, "tiles shrink: {narrow} < {wide}");
        crate::settings::discard_decrypted_cache();
    }

    /// A locked plan finish is previewed as soon as it is chosen: worn
    /// without saving, its details open with a link to Billing and no other
    /// control. A click off the grid ends the preview and folds them away.
    /// Earned finishes are never tried on; their details show the credits
    /// used toward them. A second click keeps the details open. Dracula is
    /// on every plan, so even Free wears and saves it at once.
    #[gpui::test]
    fn locked_finishes_preview_without_saving(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        // Settled layout: what a choice reveals unfolds at once.
        cx.update(|_, cx| cx.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Free),
                credits_used: Some(720_000.),
                credits_per_usd: Some(1_000.),
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        use crate::ui::theme::Preference;
        let saved = settings.read_with(cx, |this, _| this.settings.theme.clone());
        let saved_preference = Preference::parse(&saved);
        let click = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
            let bounds = cx.debug_bounds(selector).expect(selector);
            cx.simulate_click(bounds.center(), gpui::Modifiers::default());
            cx.run_until_parked();
        };
        let worn =
            |cx: &mut gpui::VisualTestContext| cx.update(|_, _| crate::ui::theme::preference());
        // Above the grid, on the card it sits in: nothing there to press.
        let click_off = |cx: &mut gpui::VisualTestContext| {
            let row = cx.debug_bounds("setting-theme-row").expect("theme row");
            cx.simulate_click(
                gpui::point(row.left() + px(40.), row.top() - px(12.)),
                gpui::Modifiers::default(),
            );
            cx.run_until_parked();
        };

        click(cx, "setting-appearance-steel");
        settings.update(cx, |this, _| {
            assert_eq!(this.settings.theme, saved, "a locked finish is not saved");
            assert_eq!(
                this.finish_disclosed,
                Some(crate::ui::theme::Preference::Steel)
            );
            assert_eq!(
                this.finish_preview(),
                Some(crate::ui::theme::Preference::Steel)
            );
            assert!(this.finish_upgrade_shown());
        });
        assert_eq!(
            worn(cx),
            crate::ui::theme::Preference::Steel,
            "choosing it tries it on"
        );
        assert!(cx.debug_bounds("setting-finish-upgrade").is_some());

        // Another locked plan finish is previewed in its place, and a second
        // click on the one being previewed changes nothing.
        click(cx, "setting-appearance-olive");
        assert_eq!(worn(cx), crate::ui::theme::Preference::Olive);
        click(cx, "setting-appearance-steel");
        click(cx, "setting-appearance-steel");
        assert_eq!(worn(cx), crate::ui::theme::Preference::Steel);
        settings.update(cx, |this, _| assert_eq!(this.settings.theme, saved));

        // A click off the grid is the way out: the saved look comes back
        // and the details fold away. Choosing the tile again tries it on
        // again.
        click_off(cx);
        assert_eq!(worn(cx), saved_preference);
        settings.update(cx, |this, _| {
            assert_eq!(this.finish_preview(), None);
            assert_eq!(this.finish_disclosed, None);
            assert_eq!(this.settings.theme, saved);
            assert!(!this.finish_upgrade_shown());
        });
        assert!(cx.debug_bounds("setting-finish-details-copy").is_none());
        click(cx, "setting-appearance-steel");
        assert_eq!(worn(cx), crate::ui::theme::Preference::Steel);

        // Enamel is earned, never tried on: choosing it during a preview
        // ends the preview, and its details show the credits used toward
        // it, level with its name.
        click(cx, "setting-appearance-enamel");
        assert_eq!(worn(cx), saved_preference);
        settings.update(cx, |this, _| {
            assert_eq!(
                this.finish_disclosed,
                Some(crate::ui::theme::Preference::Enamel)
            );
            assert_eq!(this.finish_preview(), None);
            assert!(!this.finish_upgrade_shown());
            assert_eq!(
                this.finish_holdings()
                    .goal(crate::ui::theme::Preference::Enamel),
                Some(10_000_000.)
            );
        });
        assert!(cx.debug_bounds("setting-finish-upgrade").is_none());
        let copy = cx
            .debug_bounds("setting-finish-details-copy")
            .expect("details copy renders");
        let progress = cx
            .debug_bounds("setting-finish-progress")
            .expect("Enamel shows its progress");
        assert!(
            progress.left() >= copy.right(),
            "{progress:?} beside {copy:?}"
        );
        assert!(
            progress.center().y > copy.top() && progress.center().y < copy.bottom(),
            "{progress:?} level with {copy:?}"
        );
        // The name and the line under it sit close together, as in every
        // Settings row: one line each at a tight leading, 2 px apart (gpui's
        // default leading put them 46 px tall).
        assert!(
            copy.size.height < px(40.),
            "{copy:?} keeps its title and description together"
        );
        settings.update(cx, |this, cx| {
            this.preview_finish(crate::ui::theme::Preference::Enamel, cx)
        });
        assert_eq!(worn(cx), saved_preference, "nothing previews Enamel");

        // A second click on the open finish keeps its details open; a click
        // off the grid puts them away and changes nothing else.
        click(cx, "setting-appearance-enamel");
        settings.update(cx, |this, _| {
            assert_eq!(
                this.finish_disclosed,
                Some(crate::ui::theme::Preference::Enamel)
            )
        });
        assert!(cx.debug_bounds("setting-finish-details-copy").is_some());
        click_off(cx);
        settings.update(cx, |this, _| {
            assert_eq!(this.finish_disclosed, None);
            assert_eq!(this.settings.theme, saved);
            assert_eq!(this.section, Section::Appearance);
        });
        assert_eq!(worn(cx), saved_preference);
        assert!(cx.debug_bounds("setting-finish-details-copy").is_none());

        // Choosing a held finish during a preview wears and saves it.
        click(cx, "setting-appearance-steel");
        assert_eq!(worn(cx), crate::ui::theme::Preference::Steel);
        click(cx, "setting-appearance-dracula");
        assert_eq!(worn(cx), crate::ui::theme::Preference::Dracula);
        settings.update(cx, |this, _| {
            assert_eq!(this.settings.theme, "dracula", "Free holds Dracula");
            assert_eq!(this.finish_preview(), None);
            assert_eq!(this.finish_disclosed, None);
        });

        // Upgrade leaves the page for Billing, and the preview with it.
        click(cx, "setting-appearance-steel");
        click(cx, "setting-finish-upgrade");
        settings.update(cx, |this, _| {
            assert_eq!(this.section, Section::Billing);
            assert_eq!(this.finish_preview(), None);
        });
        assert_eq!(worn(cx), crate::ui::theme::Preference::Dracula);
        assert!(!cx.update(|_, _| crate::ui::theme::previewing()));
        crate::settings::discard_decrypted_cache();
    }

    /// Upgrade is the Tab stop after the grid's one, pressed by Space as by
    /// Enter.
    #[gpui::test]
    fn upgrade_is_reached_and_pressed_from_the_keyboard(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Pro),
                ..Default::default()
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let steel = cx
            .debug_bounds("setting-appearance-steel")
            .expect("Steel renders");
        cx.simulate_click(steel.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        // The tiles after Steel are not Tab stops: Upgrade is next.
        cx.simulate_keystrokes("tab space");
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert_eq!(this.section, Section::Billing, "Space on Upgrade");
            assert_eq!(this.finish_preview(), None);
        });
        crate::settings::discard_decrypted_cache();
    }

    /// In a window too short for the grid, keyboard focus brings what it
    /// lands on into the pane: an arrow onto a tile below it, which it
    /// chooses, and Tab onto Upgrade.
    #[gpui::test]
    fn keyboard_focus_in_the_theme_grid_scrolls_into_view(cx: &mut TestAppContext) {
        const HEIGHT: f32 = 300.;
        struct ShortHost {
            settings: Entity<SettingsScreen>,
        }
        impl Render for ShortHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div()
                    .w(px(1200.))
                    .h(px(HEIGHT))
                    .flex()
                    .flex_col()
                    .child(self.settings.clone())
            }
        }
        use crate::ui::settings::finishes::TILES;
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        cx.update(crate::desktop::register_key_bindings);
        let settings = dropdown_screen(cx, false);
        let (_host, cx) = cx.add_window_view(|_window, _cx| ShortHost {
            settings: settings.clone(),
        });
        cx.simulate_resize(gpui::size(px(1200.), px(HEIGHT)));
        cx.update(|window, cx| {
            window.activate_window();
            cx.set_reduce_motion(true);
        });
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Pro),
                credits_used: Some(720_000.),
                credits_per_usd: Some(1_000.),
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let carbon = TILES
            .iter()
            .position(|&tile| tile == crate::ui::theme::Preference::Carbon)
            .expect("Carbon is in the grid");
        let pane = |cx: &mut gpui::VisualTestContext| {
            settings.read_with(cx, |this, _| this.pane_scroll.bounds())
        };
        let shown = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
            let bounds = cx.debug_bounds(selector).expect(selector);
            let pane = pane(cx);
            bounds.top() >= pane.top() - px(1.) && bounds.bottom() <= pane.bottom() + px(1.)
        };
        // The next frame scrolls, and draws where it lands.
        let next_frame = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
            });
            cx.run_until_parked();
        };

        // Focus is on Carbon, as a click leaves it; Steel is below the pane.
        cx.update(|window, app| {
            let handle = settings.read(app).theme_card_focus[carbon].clone();
            window.focus(&handle, app);
        });
        cx.run_until_parked();
        assert!(
            !shown(cx, "setting-appearance-steel"),
            "Steel starts out of sight"
        );
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        settings.read_with(cx, |this, _| {
            assert_eq!(
                this.finish_preview(),
                Some(crate::ui::theme::Preference::Steel),
                "the arrow chose Steel"
            );
        });
        next_frame(cx);
        assert!(
            shown(cx, "setting-appearance-steel"),
            "the arrow brings Steel into view"
        );

        // Back at the top, Upgrade is out of sight until Tab reaches it.
        settings.update(cx, |this, cx| {
            this.pane_scroll.set_offset(gpui::point(px(0.), px(0.)));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            !shown(cx, "setting-finish-upgrade"),
            "Upgrade starts out of sight"
        );
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        cx.update(|window, app| {
            assert!(settings.read(app).theme_upgrade_focus.is_focused(window));
        });
        next_frame(cx);
        assert!(
            shown(cx, "setting-finish-upgrade"),
            "Tab brings Upgrade into view"
        );
        crate::settings::discard_decrypted_cache();
    }

    /// A finish chosen before billing answers waits for the answer: an
    /// owned one is then worn and saved, never offered as an upgrade.
    #[gpui::test]
    fn a_choice_waits_for_the_plan(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.finish_override = Default::default();
            this.billing.status = None;
            this.billing.status_pending = 1;
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
            this.choose_finish(crate::ui::theme::Preference::Steel, cx);
            assert_eq!(
                this.finish_pending,
                Some(crate::ui::theme::Preference::Steel)
            );
            assert_eq!(this.finish_preview(), None, "no preview of an owned finish");
            assert_eq!(this.finish_disclosed, None, "no upgrade offered");

            // Billing answers Max.
            this.billing.status_pending = 0;
            this.finish_override.tier = Some(crate::billing::PlanTier::Max);
            this.reconcile_finishes(cx);
            assert_eq!(this.finish_pending, None);
            assert_eq!(this.settings.theme, "steel", "chosen once known");
        });
        assert_eq!(
            cx.update(|_, _| crate::ui::theme::preference()),
            crate::ui::theme::Preference::Steel
        );
        crate::settings::discard_decrypted_cache();
    }

    /// A saved plan finish the account no longer holds gives way to Auto,
    /// shown as the current theme, and stays saved for when the plan does.
    #[gpui::test]
    fn a_downgrade_wears_auto_and_keeps_the_choice(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings {
            theme: "steel".into(),
            ..Default::default()
        });
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        use crate::ui::theme::Preference;
        settings.update(cx, |this, cx| {
            crate::ui::theme::apply_preference(crate::ui::theme::Preference::Steel, cx);
            // The screen starts from default settings; save Steel as the
            // app would have.
            this.settings.theme = "steel".into();
            this.theme = crate::ui::theme::Preference::Steel;
            this.select_section(Section::Appearance, cx);
            assert_eq!(
                this.shown_theme(),
                crate::ui::theme::Preference::Steel,
                "an unknown plan keeps it"
            );
            this.take_plan_reading(Some(crate::billing::PlanTier::Pro), cx);
            assert_eq!(this.shown_theme(), Preference::System);
            assert_eq!(this.settings.theme, "steel", "the choice stays saved");
        });
        assert_eq!(
            cx.update(|_, _| crate::ui::theme::preference()),
            Preference::System
        );
        settings.update(cx, |this, cx| {
            this.take_plan_reading(Some(crate::billing::PlanTier::Max), cx);
        });
        assert_eq!(
            cx.update(|_, _| crate::ui::theme::preference()),
            crate::ui::theme::Preference::Steel,
            "it comes back with the plan"
        );
        crate::settings::discard_decrypted_cache();
    }

    /// A finish chosen while the plan loads waits only until something
    /// newer happens: another look, Done or a click away lets it go, so a
    /// late answer, whatever it says, neither saves it over the newer
    /// choice nor starts a preview behind it.
    #[gpui::test]
    fn a_newer_choice_outranks_a_finish_waiting_for_the_plan(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        use crate::billing::PlanTier;
        use crate::ui::theme::Preference;
        #[derive(Clone, Copy, Debug)]
        enum Newer {
            Look,
            Done,
            ClickAway,
        }
        for newer in [Newer::Look, Newer::Done, Newer::ClickAway] {
            for answer in [Some(PlanTier::Max), Some(PlanTier::Pro), None] {
                let case = format!("{newer:?}, then billing answers {answer:?}");
                settings.update(cx, |this, cx| {
                    // Graphite is saved, the plan is still loading, and the
                    // grid is open.
                    this.choose_theme(Preference::Dark, cx);
                    this.plan_tier = None;
                    this.theme_picker_open = true;
                    this.select_section(Section::Appearance, cx);
                    this.billing.status_pending = 1;
                    this.choose_finish(crate::ui::theme::Preference::Steel, cx);
                    assert_eq!(
                        this.finish_pending,
                        Some(crate::ui::theme::Preference::Steel),
                        "{case}"
                    );
                    match newer {
                        Newer::Look => this.choose_theme(Preference::Light, cx),
                        Newer::Done => this.toggle_theme_picker(cx),
                        Newer::ClickAway => this.dismiss_finish_details(cx),
                    }
                    this.billing.status_pending = 0;
                    this.take_plan_reading(answer, cx);
                    let kept = match newer {
                        Newer::Look => "light",
                        Newer::Done | Newer::ClickAway => "dark",
                    };
                    assert_eq!(this.settings.theme, kept, "{case}: the newer choice stays");
                    assert_eq!(this.finish_preview(), None, "{case}: nothing is previewed");
                    assert!(!this.finish_upgrade_shown(), "{case}: no upgrade offered");
                });
                let worn = cx.update(|_, _| crate::ui::theme::preference());
                assert_eq!(
                    worn.as_str(),
                    settings.read_with(cx, |this, _| this.settings.theme.clone()),
                    "{case}: the saved look is worn"
                );
                assert!(
                    !cx.update(|_, _| crate::ui::theme::previewing()),
                    "{case}: no hidden preview"
                );
            }
        }

        // Waiting for one answer puts away a preview already on screen: a
        // pending tile never leaves another finish worn.
        settings.update(cx, |this, cx| {
            this.take_plan_reading(Some(PlanTier::Pro), cx);
            this.theme_picker_open = true;
            this.choose_finish(crate::ui::theme::Preference::Steel, cx);
            assert_eq!(
                this.finish_preview(),
                Some(crate::ui::theme::Preference::Steel)
            );
            this.finish_credits = None;
            this.finish_credits_loading = true;
            this.choose_finish(crate::ui::theme::Preference::Enamel, cx);
            assert_eq!(
                this.finish_pending,
                Some(crate::ui::theme::Preference::Enamel)
            );
            assert_eq!(this.finish_preview(), None, "the Steel preview ends");
            assert!(!this.finish_upgrade_shown(), "and its Upgrade goes with it");
        });
        assert!(!cx.update(|_, _| crate::ui::theme::previewing()));
        crate::settings::discard_decrypted_cache();
    }

    /// With two status loads out, the newest failing first: the older
    /// load's plan still shows on the page, clears the newest's error, and
    /// settles a click waiting on the plan. An older answer landing after a
    /// newer one changes neither.
    #[gpui::test]
    fn an_older_status_answer_counts_when_the_newest_fails(cx: &mut TestAppContext) {
        use crate::billing::{BillingStatus, PlanReading, PlanTier};
        use crate::ui::theme::Preference;
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        cx.run_until_parked();
        let plan = |name: &str, rank: f64| BillingStatus {
            plan_group: Some("individual".into()),
            plan_rank: Some(rank),
            product_name: Some(name.into()),
            ..BillingStatus::default()
        };
        settings.update(cx, |this, cx| {
            this.finish_override = Default::default();
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
            this.plan_tier = None;
            this.billing.status = None;
            // Two loads out, the older asked first.
            let older = (this.billing.loads + 1, PlanReading::ask());
            let newer = (this.billing.loads + 2, PlanReading::ask());
            this.billing.loads += 2;
            this.billing.status_pending = 2;
            this.choose_finish(crate::ui::theme::Preference::Steel, cx);
            assert_eq!(
                this.finish_pending,
                Some(crate::ui::theme::Preference::Steel)
            );

            this.take_billing_status(newer.0, newer.1, Err("offline".into()), cx);
            assert!(this.billing.status_error.is_some());
            assert_eq!(
                this.finish_pending,
                Some(crate::ui::theme::Preference::Steel),
                "the older load is still out"
            );
            this.take_billing_status(older.0, older.1, Ok(plan("Max", 2.)), cx);
            assert!(
                this.billing.status.is_some() && this.billing.status_error.is_none(),
                "the plan that came back shows"
            );
            assert_eq!(this.plan_tier(), Some(PlanTier::Max));
            assert_eq!(this.finish_pending, None, "the click settles");
            assert_eq!(this.settings.theme, "steel", "and is chosen");

            // A newer load names Pro; the older Max landing after it again
            // changes neither the page nor the plan.
            let newest = (this.billing.loads + 1, PlanReading::ask());
            this.billing.loads += 1;
            this.billing.status_pending = 1;
            this.take_billing_status(newest.0, newest.1, Ok(plan("Pro", 1.)), cx);
            this.take_billing_status(older.0, older.1, Ok(plan("Max", 2.)), cx);
            assert_eq!(
                this.billing
                    .status
                    .as_ref()
                    .and_then(|s| s.product_name.as_deref()),
                Some("Pro")
            );
            assert_eq!(this.plan_tier(), Some(PlanTier::Pro));
        });
        assert_eq!(
            cx.update(|_, _| crate::ui::theme::preference()),
            Preference::System,
            "Pro wears Auto for the saved Steel"
        );
        crate::settings::discard_decrypted_cache();
    }

    /// Two status loads out, A asked before B, and Steel chosen while the
    /// plan is unknown. If both fail, B first, the choice waits for A and
    /// is let go with it, saying the plan could not be checked. If B names
    /// Pro first, the choice settles on it, and A's Max landing later
    /// changes neither the plan, the page nor the preview.
    #[gpui::test]
    fn a_choice_waiting_on_two_status_loads_settles_with_the_last(cx: &mut TestAppContext) {
        use crate::billing::{BillingStatus, PlanReading, PlanTier};
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        cx.run_until_parked();
        let plan = |name: &str, rank: f64| BillingStatus {
            plan_group: Some("individual".into()),
            plan_rank: Some(rank),
            product_name: Some(name.into()),
            ..BillingStatus::default()
        };
        /// Loads A and B out, A asked first, with no plan known, and Steel
        /// chosen: it waits.
        fn two_loads_out(
            this: &mut SettingsScreen,
            cx: &mut Context<SettingsScreen>,
        ) -> [(u32, u64); 2] {
            this.plan_tier = None;
            this.billing.status = None;
            this.billing.status_error = None;
            let a = (this.billing.loads + 1, PlanReading::ask());
            let b = (this.billing.loads + 2, PlanReading::ask());
            this.billing.loads += 2;
            this.billing.status_pending = 2;
            this.choose_finish(crate::ui::theme::Preference::Steel, cx);
            assert_eq!(
                this.finish_pending,
                Some(crate::ui::theme::Preference::Steel)
            );
            [a, b]
        }
        settings.update(cx, |this, cx| {
            this.finish_override = Default::default();
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
            let [a, b] = two_loads_out(this, cx);
            this.take_billing_status(b.0, b.1, Err("offline".into()), cx);
            assert_eq!(
                this.finish_pending,
                Some(crate::ui::theme::Preference::Steel),
                "A is still out"
            );
            assert_eq!(this.finish_unchecked, None);
            this.take_billing_status(a.0, a.1, Err("offline".into()), cx);
            assert_eq!(this.billing.status_pending, 0);
            assert_eq!(this.finish_pending, None, "the last load out lets it go");
            assert_eq!(
                this.finish_unchecked,
                Some(crate::ui::theme::Preference::Steel)
            );
            assert!(this.billing.status_error.is_some(), "B's failure shows");
            assert_ne!(this.settings.theme, "steel");
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("setting-finish-unchecked").is_some(),
            "the grid says the plan could not be checked"
        );

        settings.update(cx, |this, cx| {
            let [a, b] = two_loads_out(this, cx);
            assert_eq!(this.finish_unchecked, None, "a new choice clears it");
            this.take_billing_status(b.0, b.1, Ok(plan("Pro", 1.)), cx);
            assert_eq!(this.plan_tier(), Some(PlanTier::Pro));
            assert_eq!(this.finish_pending, None, "the newest plan settles it");
            assert_eq!(
                this.finish_preview(),
                Some(crate::ui::theme::Preference::Steel),
                "Pro previews Steel"
            );
            this.take_billing_status(a.0, a.1, Ok(plan("Max", 2.)), cx);
            assert_eq!(this.billing.status_pending, 0);
            assert_eq!(
                this.plan_tier(),
                Some(PlanTier::Pro),
                "A's older Max is not taken"
            );
            assert_eq!(
                this.billing
                    .status
                    .as_ref()
                    .and_then(|s| s.product_name.as_deref()),
                Some("Pro")
            );
            assert_eq!(
                this.finish_preview(),
                Some(crate::ui::theme::Preference::Steel)
            );
            assert_ne!(this.settings.theme, "steel", "nor is Steel saved");
        });
        crate::settings::discard_decrypted_cache();
    }

    /// A billing read that failed leaves the plan unknown: choosing a Max
    /// finish asks again and waits, and offers neither a preview nor an
    /// upgrade, however often the read fails. Once the choice is let go,
    /// the grid says the plan couldn't be checked, until a reading names
    /// the plan.
    #[gpui::test]
    fn a_failed_plan_read_offers_no_preview_or_upgrade_and_says_so(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        let loads = settings.update(cx, |this, cx| {
            this.finish_override = Default::default();
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
            // Billing failed: no tier, and nothing on its way.
            this.plan_tier = None;
            this.billing.status = None;
            this.billing.status_pending = 0;
            this.billing.loads
        });
        cx.run_until_parked();
        let saved = settings.read_with(cx, |this, _| this.settings.theme.clone());
        let steel = cx
            .debug_bounds("setting-appearance-steel")
            .expect("Steel renders");
        cx.simulate_click(steel.center(), gpui::Modifiers::default());
        settings.update(cx, |this, _| {
            assert!(this.billing.loads > loads, "the click asks billing again");
            assert_eq!(
                this.finish_preview(),
                None,
                "no preview of a finish it may hold"
            );
            assert!(!this.finish_upgrade_shown(), "no upgrade offered");
        });
        cx.run_until_parked();
        settings.update(cx, |this, cx| {
            // The second read fails too, whenever it answers.
            this.billing.status_pending = 0;
            this.take_plan_reading(None, cx);
            assert_eq!(this.finish_pending, None, "a failed answer lets it go");
            assert_eq!(this.finish_preview(), None, "still no preview");
            assert!(!this.finish_upgrade_shown(), "still no upgrade");
            assert_eq!(this.settings.theme, saved, "and nothing is saved");
            assert_eq!(
                this.finish_unchecked,
                Some(crate::ui::theme::Preference::Steel),
                "the click that was let go is answered"
            );
        });
        cx.run_until_parked();
        assert!(!cx.update(|_, _| crate::ui::theme::previewing()));
        assert!(cx.debug_bounds("setting-finish-upgrade").is_none());
        assert!(
            cx.debug_bounds("setting-finish-unchecked").is_some(),
            "the grid says the plan couldn't be checked"
        );
        settings.update(cx, |this, cx| {
            this.take_plan_reading(Some(crate::billing::PlanTier::Pro), cx);
            assert_eq!(this.finish_unchecked, None, "a reading takes it away");
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("setting-finish-unchecked").is_none());
        crate::settings::discard_decrypted_cache();
    }

    /// Billing confirming a previewed finish, or an earned one whose
    /// details are open, folds the details away and saves nothing: only a
    /// choice made while waiting for the answer is ever chosen again.
    #[gpui::test]
    fn an_answer_never_saves_a_preview_or_open_details(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        use crate::billing::PlanTier;
        settings.update(cx, |this, cx| {
            this.choose_theme(crate::ui::theme::Preference::Dracula, cx);
            this.finish_override = crate::ui::settings::finishes::Holdings {
                credits_used: Some(720_000.),
                credits_per_usd: Some(1_000.),
                ..Default::default()
            };
            this.take_plan_reading(Some(PlanTier::Pro), cx);
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
            this.choose_finish(crate::ui::theme::Preference::Steel, cx);
            assert_eq!(
                this.finish_preview(),
                Some(crate::ui::theme::Preference::Steel)
            );

            // The account turns out to hold Max.
            this.take_plan_reading(Some(PlanTier::Max), cx);
            assert_eq!(this.settings.theme, "dracula", "the preview is not saved");
            assert_eq!(this.finish_preview(), None, "it ends");
            assert_eq!(this.finish_disclosed, None, "and its details fold away");

            // Credits arrive past Enamel's goal while its details are open.
            this.choose_finish(crate::ui::theme::Preference::Enamel, cx);
            assert_eq!(
                this.finish_disclosed,
                Some(crate::ui::theme::Preference::Enamel)
            );
            this.finish_override.credits_used = Some(10_000_000.);
            this.reconcile_finishes(cx);
            assert_eq!(this.settings.theme, "dracula", "Enamel is not saved");
            assert_eq!(this.finish_disclosed, None, "its details fold away");
        });
        assert_eq!(
            cx.update(|_, _| crate::ui::theme::preference()),
            crate::ui::theme::Preference::Dracula,
            "the saved look is worn"
        );
        assert!(!cx.update(|_, _| crate::ui::theme::previewing()));
        crate::settings::discard_decrypted_cache();
    }

    /// The saved earned finish stays unlocked while it is worn, even once
    /// the credits billing sums over its months fall below its goal: no
    /// lock, no progress, and choosing it keeps it.
    #[gpui::test]
    fn a_worn_earned_finish_is_never_drawn_locked(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.choose_theme(crate::ui::theme::Preference::Gilded, cx);
            // Below both goals now that older months have dropped away.
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Pro),
                credits_used: Some(1_000_000.),
                credits_per_usd: Some(1_000.),
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("setting-theme-needs-enamel").is_some(),
            "Enamel, not worn, shows what it takes"
        );
        assert!(
            cx.debug_bounds("setting-theme-needs-gilded").is_none(),
            "worn Gilded shows no lock"
        );
        let gilded = cx
            .debug_bounds("setting-appearance-gilded")
            .expect("Gilded renders");
        cx.simulate_click(gilded.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert_eq!(this.finish_disclosed, None, "no progress to show");
            assert_eq!(this.settings.theme, "gilded", "it stays saved");
        });
        assert_eq!(
            cx.update(|_, _| crate::ui::theme::preference()),
            crate::ui::theme::Preference::Gilded
        );
        crate::settings::discard_decrypted_cache();
    }

    /// Credits toward the earned finishes are read on arriving at
    /// Appearance, not whenever Settings opens nor again on a click of the
    /// page it is on. A choice whose read failed asks again only for what
    /// is missing and not already on its way, and a plan finish's asks for
    /// the plan alone, not Billing's balance and plans.
    #[gpui::test]
    fn credits_are_read_on_arrival_and_retried_only_where_missing(cx: &mut TestAppContext) {
        let settings = dropdown_screen(cx, false);
        cx.run_until_parked();
        // The backend calls a step makes: every call is a bridged task, and
        // the ones before it have answered and been dropped.
        let requests = |this: &SettingsScreen| this.bridged_tasks.borrow().len();
        let settle = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            settings.update(cx, |this, _| this.bridged_tasks.borrow_mut().clear());
        };
        settle(cx);
        settings.update(cx, |this, cx| {
            assert!(!this.finish_credits_loading, "General asks for none");
            this.select_section(Section::Appearance, cx);
            assert!(this.finish_credits_loading, "Appearance asks");
            assert_eq!(requests(this), 2, "the credits used and the rate");
        });
        settle(cx);
        settings.update(cx, |this, cx| {
            this.select_section(Section::Appearance, cx);
            assert_eq!(
                requests(this),
                0,
                "a click on the page it is on asks for none"
            );
        });

        // The credits used read in; the rate failed. Choosing Enamel asks
        // for the rate alone. (Each step sets the reads' outcome itself: the
        // test backend's requests need not have answered yet.)
        settle(cx);
        settings.update(cx, |this, cx| {
            this.theme_picker_open = true;
            this.finish_credits = Some(720_000.);
            this.finish_credits_loading = false;
            this.usage.prices_loading = false;
            this.choose_finish(crate::ui::theme::Preference::Enamel, cx);
            assert_eq!(requests(this), 1, "the rate alone");
            assert!(this.usage.prices_loading && !this.finish_credits_loading);
        });

        // Out of order: the credits used failed while the rate is still on
        // its way. The credits used are asked for again, the rate is not.
        settle(cx);
        settings.update(cx, |this, cx| {
            this.finish_credits = None;
            this.finish_credits_loading = false;
            this.usage.prices_loading = true;
            this.choose_finish(crate::ui::theme::Preference::Enamel, cx);
            assert_eq!(requests(this), 1, "the credits used alone");
            assert!(this.finish_credits_loading);
            assert_eq!(
                this.finish_pending,
                Some(crate::ui::theme::Preference::Enamel)
            );
            this.usage.prices_loading = false;
        });

        // And the other way round: the rate failed while the credits used
        // are on their way.
        settle(cx);
        settings.update(cx, |this, cx| {
            this.finish_pending = None;
            this.finish_credits_loading = true;
            this.usage.prices_loading = false;
            this.choose_finish(crate::ui::theme::Preference::Enamel, cx);
            assert_eq!(requests(this), 1, "the rate alone");
            assert!(this.usage.prices_loading);
            this.finish_credits_loading = false;
        });

        // The plan failed: Steel asks for the plan alone.
        settle(cx);
        settings.update(cx, |this, cx| {
            this.plan_tier = None;
            this.billing.status_pending = 0;
            let loads = this.billing.loads;
            this.choose_finish(crate::ui::theme::Preference::Steel, cx);
            assert_eq!(this.billing.loads, loads + 1, "the plan is asked for");
            assert_eq!(requests(this), 1, "and nothing else Billing shows");
        });

        // Leaving and coming back is a new visit.
        settle(cx);
        settings.update(cx, |this, cx| {
            this.select_section(Section::General, cx);
            this.select_section(Section::Appearance, cx);
            assert!(this.finish_credits_loading, "a new visit asks again");
        });
        cx.run_until_parked();
    }

    /// With motion on, a locked finish's details unfold under the grid as
    /// the custom credit amount does: the row grows through the heights in
    /// between instead of jumping. A second click, even on the tile's ring
    /// past the row's edge, leaves them be; a click off the grid folds them
    /// back the same way.
    #[gpui::test]
    fn finish_details_unfold_and_fold_away(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        use crate::ui::motion;
        let start = std::time::Instant::now();
        motion::set_test_now(Some(start));
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(false));
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Pro),
                credits_used: Some(720_000.),
                credits_per_usd: Some(1_000.),
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let frame_at = |at: std::time::Instant, cx: &mut gpui::VisualTestContext| {
            motion::set_test_now(Some(at));
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
            });
            cx.run_until_parked();
        };
        let bottom = |cx: &mut gpui::VisualTestContext| {
            f32::from(
                cx.debug_bounds("setting-theme-row")
                    .expect("finish row")
                    .bottom(),
            )
        };
        let click = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
            let bounds = cx.debug_bounds(selector).expect(selector);
            cx.simulate_click(bounds.center(), gpui::Modifiers::default());
            cx.run_until_parked();
        };
        let step = std::time::Duration::from_millis(16);
        let closed = bottom(cx);

        click(cx, "setting-appearance-gilded");
        frame_at(start + step, cx);
        frame_at(start + step * 5, cx);
        let opening = bottom(cx);
        frame_at(start + motion::PANEL.settle * 3, cx);
        let open = bottom(cx);
        assert!(
            open > closed + 40.,
            "the details add their height: {closed} to {open}"
        );
        assert!(
            opening > closed && opening < open,
            "part way open at {opening}, between {closed} and {open}"
        );

        let again = start + motion::PANEL.settle * 4;
        motion::set_test_now(Some(again));
        click(cx, "setting-appearance-gilded");
        let gilded = cx
            .debug_bounds("setting-appearance-gilded")
            .expect("Gilded's tile");
        let row = cx.debug_bounds("setting-theme-row").expect("theme row");
        assert!(gilded.right() > row.right(), "the ring hangs past the row");
        cx.simulate_click(
            gpui::point(gilded.right() - px(1.), gilded.center().y),
            gpui::Modifiers::default(),
        );
        cx.run_until_parked();
        frame_at(again + step, cx);
        frame_at(again + step * 5, cx);
        assert_eq!(bottom(cx), open, "a second click leaves the details be");

        let fold = again + step * 6;
        motion::set_test_now(Some(fold));
        cx.simulate_click(
            gpui::point(row.left() + px(40.), row.top() - px(12.)),
            gpui::Modifiers::default(),
        );
        cx.run_until_parked();
        frame_at(fold + step, cx);
        frame_at(fold + step * 5, cx);
        let folding = bottom(cx);
        assert!(
            folding > closed && folding < open,
            "part way folded at {folding}, between {closed} and {open}"
        );
        frame_at(fold + motion::PANEL.settle * 3, cx);
        assert_eq!(bottom(cx), closed);
        assert!(cx.debug_bounds("setting-finish-details-copy").is_none());
        motion::set_test_now(None);
        crate::settings::discard_decrypted_cache();
    }

    /// Under Application Vim, Escape on Appearance puts a locked finish's
    /// details away, ending any preview with them, then folds the grid,
    /// before it leaves the page.
    #[gpui::test]
    fn escape_puts_finish_details_and_the_grid_away_before_leaving(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, true);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Pro),
                credits_used: Some(1_197_762.),
                credits_per_usd: Some(1_000.),
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let worn =
            |cx: &mut gpui::VisualTestContext| cx.update(|_, _| crate::ui::theme::preference());
        let saved = worn(cx);
        let click = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
            let bounds = cx.debug_bounds(selector).expect(selector);
            cx.simulate_click(bounds.center(), gpui::Modifiers::default());
            cx.run_until_parked();
        };

        click(cx, "setting-appearance-steel");
        assert_eq!(worn(cx), crate::ui::theme::Preference::Steel);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert_eq!(this.finish_disclosed, None);
            assert_eq!(this.finish_preview(), None);
            assert_eq!(this.section, Section::Appearance, "the page stays");
        });
        assert_eq!(worn(cx), saved, "the preview ends with them");
        assert!(cx.debug_bounds("setting-finish-details-copy").is_none());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert!(!this.theme_picker_open, "the next Escape folds the grid");
            assert_eq!(this.section, Section::Appearance, "and the page stays");
        });
        crate::settings::discard_decrypted_cache();
    }

    /// Appearance shows only the current theme until Change opens the
    /// grid. Done folds it again and ends a preview with it, and leaving
    /// the page folds it too.
    #[gpui::test]
    fn theme_row_opens_the_grid_only_on_change(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Pro),
                ..Default::default()
            };
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let worn =
            |cx: &mut gpui::VisualTestContext| cx.update(|_, _| crate::ui::theme::preference());
        let saved = worn(cx);
        let click = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
            let bounds = cx.debug_bounds(selector).expect(selector);
            cx.simulate_click(bounds.center(), gpui::Modifiers::default());
            cx.run_until_parked();
        };

        assert!(
            cx.debug_bounds("setting-theme-summary").is_some(),
            "the current theme shows on arrival"
        );
        assert!(
            cx.debug_bounds("setting-appearance-steel").is_none(),
            "the grid is folded on arrival"
        );

        click(cx, "setting-appearance-toggle");
        assert!(
            cx.debug_bounds("setting-appearance-steel").is_some(),
            "Change opens the grid"
        );
        click(cx, "setting-appearance-steel");
        assert_eq!(
            worn(cx),
            crate::ui::theme::Preference::Steel,
            "a Max finish previews"
        );

        click(cx, "setting-appearance-toggle");
        settings.update(cx, |this, _| {
            assert!(!this.theme_picker_open, "Done folds the grid");
            assert_eq!(this.finish_preview(), None, "and ends the preview");
        });
        assert_eq!(worn(cx), saved, "the saved theme comes back");
        assert!(cx.debug_bounds("setting-appearance-steel").is_none());

        click(cx, "setting-appearance-toggle");
        settings.update(cx, |this, cx| {
            this.select_section(Section::General, cx);
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert!(!this.theme_picker_open, "leaving the page folds the grid");
        });
        crate::settings::discard_decrypted_cache();
    }

    /// Moving between two earned finishes keeps their meter where it is:
    /// the bar eases from one share to the other instead of emptying and
    /// filling again, and the figures keep one width as the goal counts,
    /// so nothing beside them shifts.
    #[gpui::test]
    fn earned_meter_eases_between_goals_in_place(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        use crate::ui::motion;
        let start = std::time::Instant::now();
        motion::set_test_now(Some(start));
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(false));
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Pro),
                credits_used: Some(1_197_762.),
                credits_per_usd: Some(1_000.),
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let frame_at = |at: std::time::Instant, cx: &mut gpui::VisualTestContext| {
            motion::set_test_now(Some(at));
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
            });
            cx.run_until_parked();
        };
        let click = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
            let bounds = cx.debug_bounds(selector).expect(selector);
            cx.simulate_click(bounds.center(), gpui::Modifiers::default());
            cx.run_until_parked();
        };
        let fill = |cx: &mut gpui::VisualTestContext| {
            f32::from(
                cx.debug_bounds("setting-finish-progress-fill")
                    .expect("the bar fills")
                    .size
                    .width,
            )
        };
        let meter = |cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds("setting-finish-progress")
                .expect("the meter renders")
        };
        let step = std::time::Duration::from_millis(16);
        // 1,197,762 credits used of Enamel's 10,000,000 and Gilded's
        // 21,000,000, on a 140 px bar.
        let enamel = 140. * 1_197_762. / 10_000_000.;
        let gilded = 140. * 1_197_762. / 21_000_000.;

        click(cx, "setting-appearance-enamel");
        frame_at(start + step * 2, cx);
        assert!(fill(cx) < enamel - 1., "fills as it appears: {}", fill(cx));
        let shown = start + motion::PANEL.settle * 4;
        frame_at(shown, cx);
        assert!(
            (fill(cx) - enamel).abs() < 0.5,
            "Enamel's share: {}",
            fill(cx)
        );
        let place = meter(cx);

        motion::set_test_now(Some(shown));
        click(cx, "setting-appearance-gilded");
        frame_at(shown + step, cx);
        frame_at(shown + step * 5, cx);
        let easing = fill(cx);
        assert!(
            easing < enamel - 1. && easing > gilded + 1.,
            "eases down from Enamel's share without emptying: {easing}"
        );
        assert_eq!(meter(cx), place, "the meter holds still as the goal counts");
        let settled = shown + motion::PANEL.settle * 4;
        frame_at(settled, cx);
        assert!(
            (fill(cx) - gilded).abs() < 0.5,
            "Gilded's share: {}",
            fill(cx)
        );
        assert_eq!(meter(cx), place);

        motion::set_test_now(Some(settled));
        click(cx, "setting-appearance-enamel");
        frame_at(settled + step * 5, cx);
        let returning = fill(cx);
        assert!(
            returning > gilded + 1. && returning < enamel - 1.,
            "and back up the same way: {returning}"
        );
        frame_at(settled + motion::PANEL.settle * 4, cx);
        assert!(
            (fill(cx) - enamel).abs() < 0.5,
            "Enamel's share again: {}",
            fill(cx)
        );
        assert_eq!(meter(cx), place);
        motion::set_test_now(None);
        crate::settings::discard_decrypted_cache();
    }

    /// Without Application Vim the Theme grid is one Tab stop, as a radio
    /// group is: Tab from Change lands on the chosen tile and the next Tab
    /// leaves the grid. Arrows walk all twelve tiles and come round again,
    /// Space and Enter press the focused one, and Space on Change folds the
    /// grid. (Under Application Vim, Space is the leader prefix and Enter
    /// activates the Vim target.)
    #[gpui::test]
    fn theme_tiles_are_keyboard_tab_stops(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Max),
                credits_used: Some(100_000_000.),
                credits_per_usd: Some(1_000.),
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let tiles = crate::ui::settings::finishes::TILES.len();
        let change = tiles;
        // The tile, or Change (after the tiles), that has focus.
        let focused = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| {
                let this = settings.read(app);
                this.theme_card_focus
                    .iter()
                    .chain([&this.theme_toggle_focus])
                    .position(|handle| handle.is_focused(window))
            })
        };
        let light = cx
            .debug_bounds("setting-appearance-light")
            .expect("Cloud renders");
        cx.simulate_click(light.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(focused(cx), Some(1), "a click focuses Cloud");

        cx.simulate_keystrokes("shift-tab");
        assert_eq!(
            focused(cx),
            Some(change),
            "Change is the stop before the grid"
        );
        cx.simulate_keystrokes("tab");
        assert_eq!(focused(cx), Some(1), "the grid's stop is the chosen tile");
        cx.simulate_keystrokes("tab");
        assert_eq!(focused(cx), None, "the next Tab leaves the grid");
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(focused(cx), Some(1));

        // Right walks every tile once in reading order, choosing each,
        // and comes back round to Cloud.
        let mut visited = Vec::new();
        for _ in 0..tiles {
            cx.simulate_keystrokes("right");
            cx.run_until_parked();
            visited.push(focused(cx).expect("focus stays in the grid"));
        }
        let expected: Vec<usize> = (2..tiles).chain([0, 1]).collect();
        assert_eq!(visited, expected);
        settings.update(cx, |this, _| assert_eq!(this.settings.theme, "light"));

        // Down to Titanium; the grid's stop follows the choice.
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        settings.update(cx, |this, _| assert_eq!(this.settings.theme, "titanium"));
        cx.simulate_keystrokes("tab shift-tab");
        assert_eq!(focused(cx), Some(5), "Tab back returns to the new choice");
        cx.simulate_keystrokes("left space");
        cx.run_until_parked();
        settings.update(cx, |this, _| assert_eq!(this.settings.theme, "carbon"));

        cx.simulate_keystrokes("shift-tab space");
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert!(!this.theme_picker_open, "Space on Done folds the grid");
        });
        assert_eq!(focused(cx), Some(change), "Change keeps focus");
        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert!(this.theme_picker_open, "Space on Change opens it");
        });
        crate::settings::discard_decrypted_cache();
    }

    /// Without Application Vim, Escape puts away a locked finish's details,
    /// ending the preview, then folds the grid, and never leaves the page.
    /// Focus inside what folds goes back to what stays: from Upgrade to its
    /// tile, from a tile to Change.
    #[gpui::test]
    fn escape_puts_the_theme_row_away_without_application_vim(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Pro),
                ..Default::default()
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let worn =
            |cx: &mut gpui::VisualTestContext| cx.update(|_, _| crate::ui::theme::preference());
        let saved = worn(cx);
        let tiles = crate::ui::settings::finishes::TILES.len();
        let steel = crate::ui::settings::finishes::TILES
            .iter()
            .position(|&tile| tile == crate::ui::theme::Preference::Steel)
            .expect("Steel is a tile");
        let focused = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| {
                let this = settings.read(app);
                this.theme_card_focus
                    .iter()
                    .chain([&this.theme_toggle_focus, &this.theme_upgrade_focus])
                    .position(|handle| handle.is_focused(window))
            })
        };
        let bounds = cx
            .debug_bounds("setting-appearance-steel")
            .expect("Steel renders");
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(worn(cx), crate::ui::theme::Preference::Steel);
        cx.simulate_keystrokes("tab");
        assert_eq!(focused(cx), Some(tiles + 1), "Tab reaches Upgrade");

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert_eq!(this.finish_preview(), None);
            assert_eq!(this.finish_disclosed, None);
            assert!(this.theme_picker_open, "the grid stays");
        });
        assert_eq!(worn(cx), saved, "the preview ends with the details");
        assert!(cx.debug_bounds("setting-finish-upgrade").is_none());
        assert_eq!(focused(cx), Some(steel), "focus goes back to Steel");

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert!(!this.theme_picker_open, "then the grid folds")
        });
        assert_eq!(focused(cx), Some(tiles), "focus goes back to Change");

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert_eq!(
                this.section,
                Section::Appearance,
                "Escape never leaves the page"
            );
        });
        crate::settings::discard_decrypted_cache();
    }

    /// A reading that shows the account holds a previewed finish puts its
    /// details and Upgrade away; focus on Upgrade goes back to the finish's
    /// tile, where arrows and Tab carry on as ever. Focus anywhere else
    /// stays where it is.
    #[gpui::test]
    fn a_reading_that_puts_upgrade_away_hands_focus_to_its_tile(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        use crate::billing::PlanTier;
        settings.update(cx, |this, cx| {
            this.finish_override = Default::default();
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
            this.take_plan_reading(Some(PlanTier::Pro), cx);
        });
        cx.run_until_parked();
        let tiles = crate::ui::settings::finishes::TILES.len();
        let position = |finish: crate::ui::theme::Preference| {
            crate::ui::settings::finishes::TILES
                .iter()
                .position(|&tile| tile == finish)
                .expect("a tile in the grid")
        };
        let focused = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| {
                let this = settings.read(app);
                this.theme_card_focus
                    .iter()
                    .chain([&this.theme_toggle_focus, &this.theme_upgrade_focus])
                    .position(|handle| handle.is_focused(window))
            })
        };
        let steel = cx
            .debug_bounds("setting-appearance-steel")
            .expect("Steel renders");
        cx.simulate_click(steel.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        assert_eq!(focused(cx), Some(tiles + 1), "Tab reaches Upgrade");

        settings.update(cx, |this, cx| {
            this.take_plan_reading(Some(PlanTier::Max), cx)
        });
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert_eq!(this.finish_disclosed, None, "the details fold away");
        });
        assert!(cx.debug_bounds("setting-finish-upgrade").is_none());
        assert_eq!(
            focused(cx),
            Some(position(crate::ui::theme::Preference::Steel)),
            "focus goes back to Steel"
        );

        // Arrows carry on from Steel: Olive, now held, is worn and saved.
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        settings.update(cx, |this, _| assert_eq!(this.settings.theme, "olive"));
        assert_eq!(
            focused(cx),
            Some(position(crate::ui::theme::Preference::Olive))
        );
        // Tab leaves the grid, and back returns to the choice.
        cx.simulate_keystrokes("tab");
        assert_eq!(focused(cx), None, "the next Tab leaves the grid");
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(
            focused(cx),
            Some(position(crate::ui::theme::Preference::Olive))
        );

        // With focus elsewhere, a reading that folds the details leaves it.
        settings.update(cx, |this, cx| {
            this.take_plan_reading(Some(PlanTier::Pro), cx);
            this.choose_finish(crate::ui::theme::Preference::Steel, cx);
            assert_eq!(
                this.finish_preview(),
                Some(crate::ui::theme::Preference::Steel)
            );
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            let change = settings.read(app).theme_toggle_focus.clone();
            window.focus(&change, app);
        });
        settings.update(cx, |this, cx| {
            this.take_plan_reading(Some(PlanTier::Max), cx)
        });
        cx.run_until_parked();
        assert_eq!(focused(cx), Some(tiles), "Change keeps focus");
        crate::settings::discard_decrypted_cache();
    }

    /// A tile is a radio named by the words under it: its name and, while
    /// locked, its lock and what it takes. A preview is said beside them,
    /// so Max is still heard. While the grid folds away nothing in it is a
    /// control: no radios and no Upgrade.
    #[gpui::test]
    fn theme_tiles_speak_what_they_show_and_go_quiet_as_they_fold(cx: &mut TestAppContext) {
        use gpui::Element as _;
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Pro),
                ..Default::default()
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let steel = cx
            .debug_bounds("setting-appearance-steel")
            .expect("Steel renders");
        cx.simulate_click(steel.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        settings.update(cx, |this, cx| {
            use crate::ui::settings::finishes::TILES;
            let steel = TILES
                .iter()
                .position(|&tile| tile == crate::ui::theme::Preference::Steel)
                .expect("Steel is a tile");
            let open = this.grid_state(true, cx);
            let tile = this.tile_element(steel, TILES[steel], &open, cx);
            assert_eq!(tile.a11y_role(), Some(gpui::Role::RadioButton));
            let mut node = gpui::accesskit::Node::new(gpui::Role::RadioButton);
            tile.write_a11y_info(&mut node);
            assert_eq!(
                node.label(),
                None,
                "named by its footer's words, not a label of its own"
            );
            let previewing = crate::ui::i18n::tr_args(
                "settings-finish-previewing",
                [("finish", "Steel".into())],
            );
            assert_eq!(node.description(), Some(previewing.as_ref()));
            assert_eq!(
                this.upgrade_button(true, cx).a11y_role(),
                Some(gpui::Role::Button)
            );

            let folding = this.grid_state(false, cx);
            assert_eq!(
                this.tile_element(steel, TILES[steel], &folding, cx)
                    .a11y_role(),
                None,
                "a folding tile is no radio"
            );
            assert_eq!(
                this.upgrade_button(false, cx).a11y_role(),
                None,
                "a folding Upgrade is no button"
            );
        });
        crate::settings::discard_decrypted_cache();
    }

    /// The bar on an earned finish's tile shows no use as nothing, any use
    /// at all as at least a dot, and goes once the finish is held.
    #[gpui::test]
    fn a_tile_shows_no_progress_for_no_use(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        let used = |credits: f64, cx: &mut gpui::VisualTestContext| {
            settings.update(cx, |this, cx| {
                this.finish_override = crate::ui::settings::finishes::Holdings {
                    tier: Some(crate::billing::PlanTier::Free),
                    credits_used: Some(credits),
                    credits_per_usd: Some(1_000.),
                };
                this.theme_picker_open = true;
                this.select_section(Section::Appearance, cx);
                cx.notify();
            });
            cx.run_until_parked();
        };
        let fill = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
            cx.debug_bounds(selector)
                .map(|bounds| f32::from(bounds.size.width))
        };

        used(0., cx);
        assert!(
            cx.debug_bounds("setting-theme-progress-enamel").is_some(),
            "Enamel, locked, has its bar"
        );
        let none = fill(cx, "setting-theme-progress-fill-enamel");
        assert!(
            none.is_none_or(|width| width < 0.5),
            "no use fills nothing: {none:?}"
        );

        used(1., cx);
        let dot = fill(cx, "setting-theme-progress-fill-enamel").expect("a fill");
        assert!((dot - 3.).abs() < 0.5, "any use shows a dot: {dot}");

        // Enamel's goal met: held, so no lock and no bar. Gilded's is not.
        used(10_000_000., cx);
        assert!(cx.debug_bounds("setting-theme-progress-enamel").is_none());
        let gilded = fill(cx, "setting-theme-progress-fill-gilded").expect("Gilded's fill");
        assert!(gilded > 3.5, "Gilded fills its share: {gilded}");
        crate::settings::discard_decrypted_cache();
    }

    /// Details that folded away with the grid, or were left behind with
    /// the page, are forgotten: Change builds none of them again.
    #[gpui::test]
    fn the_theme_row_forgets_details_that_folded_with_it(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Pro),
                credits_used: Some(720_000.),
                credits_per_usd: Some(1_000.),
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let click = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
            let bounds = cx.debug_bounds(selector).expect(selector);
            cx.simulate_click(bounds.center(), gpui::Modifiers::default());
            cx.run_until_parked();
        };
        click(cx, "setting-appearance-enamel");
        settings.update(cx, |this, _| {
            assert_eq!(
                this.finish_details_last.get(),
                Some(crate::ui::theme::Preference::Enamel)
            );
            assert!(this.theme_folds.details.shown(false));
        });
        // Done folds the grid with the details open in it; Change opens it.
        click(cx, "setting-appearance-toggle");
        click(cx, "setting-appearance-toggle");
        settings.update(cx, |this, _| {
            assert!(this.theme_picker_open);
            assert_eq!(
                this.finish_details_last.get(),
                None,
                "Enamel's details are not built again"
            );
            assert!(!this.theme_folds.details.shown(false));
        });
        assert!(cx.debug_bounds("setting-finish-details-copy").is_none());

        // Leaving the page with the details open forgets them at once.
        click(cx, "setting-appearance-enamel");
        settings.update(cx, |this, cx| {
            this.select_section(Section::General, cx);
            assert_eq!(this.finish_details_last.get(), None);
            assert!(!this.theme_folds.details.shown(false));
            assert!(!this.theme_folds.grid.shown(false));
        });
        crate::settings::discard_decrypted_cache();
    }

    /// The earned finishes' figures are worked out once per reading:
    /// frames with the same credits used and rate reuse them, the plan
    /// moves none of them, and new credits used work them out again.
    #[gpui::test]
    fn earned_figures_are_reused_until_the_reading_moves(cx: &mut TestAppContext) {
        let settings = dropdown_screen(cx, false);
        settings.update(cx, |this, cx| {
            let holdings = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Pro),
                credits_used: Some(1_197_762.),
                credits_per_usd: Some(1_000.),
            };
            let first = this.earned_figures(&holdings, cx);
            assert!(std::rc::Rc::ptr_eq(
                &first,
                &this.earned_figures(&holdings, cx)
            ));
            let max = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Max),
                ..holdings
            };
            assert!(
                std::rc::Rc::ptr_eq(&first, &this.earned_figures(&max, cx)),
                "the plan moves no figure"
            );
            let more = crate::ui::settings::finishes::Holdings {
                credits_used: Some(2_000_000.),
                ..holdings
            };
            assert!(
                !std::rc::Rc::ptr_eq(&first, &this.earned_figures(&more, cx)),
                "new credits used, new figures"
            );
        });
        cx.run_until_parked();
    }

    /// Under Application Vim, what folds takes its selection with it:
    /// Upgrade's moves when the details fold, by a click away or a reading,
    /// or when an earned finish's details replace a preview's, and a tile's
    /// when Done folds the grid.
    #[gpui::test]
    fn folding_the_theme_row_moves_the_vim_selection_off_what_folds(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, true);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        use crate::billing::PlanTier;
        let upgrade = SettingsTarget::Appearance(AppearanceTarget::FinishUpgrade);
        let steel = SettingsTarget::Appearance(AppearanceTarget::Theme(
            crate::ui::theme::Preference::Steel,
        ));
        let selection_is_on_screen = |this: &SettingsScreen| {
            let targets = this.visible_application_targets();
            this.application_vim
                .target
                .as_ref()
                .is_some_and(|target| targets.contains(target))
        };
        settings.update(cx, |this, cx| {
            this.finish_override = Default::default();
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
            this.take_plan_reading(Some(PlanTier::Pro), cx);
            this.application_vim.region = SettingsRegion::Pane;

            this.choose_finish(crate::ui::theme::Preference::Steel, cx);
            this.application_vim.target = Some(upgrade.clone());
            this.dismiss_finish_details(cx);
            assert_ne!(this.application_vim.target.as_ref(), Some(&upgrade));
            assert!(selection_is_on_screen(this), "a click away");

            // Enamel's credits are known and short of its goal: its details
            // take over from Steel's preview, without Upgrade.
            this.finish_override.credits_used = Some(720_000.);
            this.finish_override.credits_per_usd = Some(1_000.);
            this.choose_finish(crate::ui::theme::Preference::Steel, cx);
            this.application_vim.target = Some(upgrade.clone());
            this.choose_finish(crate::ui::theme::Preference::Enamel, cx);
            assert_eq!(
                this.finish_disclosed,
                Some(crate::ui::theme::Preference::Enamel)
            );
            assert!(!this.finish_upgrade_shown());
            assert_ne!(this.application_vim.target.as_ref(), Some(&upgrade));
            assert!(selection_is_on_screen(this), "an earned finish's details");
            this.dismiss_finish_details(cx);

            this.choose_finish(crate::ui::theme::Preference::Steel, cx);
            this.application_vim.target = Some(upgrade.clone());
            this.take_plan_reading(Some(PlanTier::Max), cx);
            assert!(!this.finish_upgrade_shown());
            assert_ne!(this.application_vim.target.as_ref(), Some(&upgrade));
            assert!(selection_is_on_screen(this), "a reading");

            this.application_vim.target = Some(steel.clone());
            this.toggle_theme_picker(cx);
            assert!(!this.theme_picker_open);
            assert_ne!(this.application_vim.target.as_ref(), Some(&steel));
            assert!(selection_is_on_screen(this), "Done");
        });
        crate::settings::discard_decrypted_cache();
    }

    /// While the grid folds away after Done it is still drawn, but a click
    /// on a tile in it does nothing: Graphite, on the first row and still
    /// in sight, is not chosen.
    #[gpui::test]
    fn a_folding_grid_takes_no_clicks(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        use crate::ui::motion;
        let start = std::time::Instant::now();
        motion::set_test_now(Some(start));
        let (settings, cx) = dropdown_window(cx, false);
        cx.update(|_, cx| cx.set_reduce_motion(false));
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Pro),
                ..Default::default()
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let saved = settings.read_with(cx, |this, _| this.settings.theme.clone());
        let change = cx
            .debug_bounds("setting-appearance-toggle")
            .expect("Done renders");
        cx.simulate_click(change.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        let step = std::time::Duration::from_millis(16);
        motion::set_test_now(Some(start + step * 4));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let graphite = cx
            .debug_bounds("setting-appearance-dark")
            .expect("Graphite is still drawn as the grid folds");
        assert_ne!(saved, "dark");
        cx.simulate_click(graphite.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        settings.update(cx, |this, _| {
            assert_eq!(this.settings.theme, saved, "a folding grid chooses nothing");
            assert!(!this.theme_picker_open);
        });
        motion::set_test_now(Some(start + motion::PANEL.settle * 3));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("setting-appearance-dark").is_none(),
            "folded"
        );
        motion::set_test_now(None);
        crate::settings::discard_decrypted_cache();
    }

    /// Under Application Vim, Upgrade is a target after the grid's, and
    /// activating it opens Billing.
    #[gpui::test]
    fn upgrade_is_an_application_vim_target(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let (settings, cx) = dropdown_window(cx, true);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Pro),
                ..Default::default()
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let steel = cx
            .debug_bounds("setting-appearance-steel")
            .expect("Steel renders");
        cx.simulate_click(steel.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, app| {
            settings.update(app, |this, cx| {
                let upgrade = SettingsTarget::Appearance(AppearanceTarget::FinishUpgrade);
                assert!(
                    this.visible_application_targets().contains(&upgrade),
                    "Upgrade is a target while it shows"
                );
                this.application_vim.region = SettingsRegion::Pane;
                this.application_vim.target = Some(upgrade);
                this.execute_application_vim(SettingsApplicationCommand::Activate, window, cx);
                assert_eq!(this.section, Section::Billing);
                assert_eq!(this.finish_preview(), None);
            });
        });
        crate::settings::discard_decrypted_cache();
    }

    /// At the narrowest window, in German, a locked tile keeps its name and
    /// requirement on one line, the name giving way first but never below a
    /// few letters, and every miniature keeps its composer's send key inside
    /// its window: with Application Vim off.
    #[gpui::test]
    fn narrow_german_tiles_keep_name_requirement_and_send_key(cx: &mut TestAppContext) {
        narrow_german_tiles(cx, false);
    }

    /// The same with Application Vim's targets around each tile.
    #[gpui::test]
    fn narrow_german_tiles_keep_name_requirement_and_send_key_under_application_vim(
        cx: &mut TestAppContext,
    ) {
        narrow_german_tiles(cx, true);
    }

    fn narrow_german_tiles(cx: &mut TestAppContext, application_vim: bool) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let _localization = crate::ui::i18n::TestLocalizationGuard::enable();
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        crate::ui::i18n::initialize_saved_preference(Some("de"));
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        cx.update(crate::desktop::register_key_bindings);
        let settings = dropdown_screen(cx, application_vim);
        let (host, cx) = cx.add_window_view(|_window, _cx| ResizableHost {
            settings: settings.clone(),
            width: px(1200.),
        });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        cx.update(|_, cx| cx.set_reduce_motion(true));
        settings.update(cx, |this, cx| {
            this.finish_override = crate::ui::settings::finishes::Holdings {
                tier: Some(crate::billing::PlanTier::Free),
                credits_used: Some(720_000.),
                credits_per_usd: Some(1_000.),
            };
            this.theme_picker_open = true;
            this.select_section(Section::Appearance, cx);
        });
        cx.run_until_parked();
        let slugs = crate::ui::settings::finishes::TILES.map(|tile| ("appearance", tile.as_str()));
        // Selectors are looked up by static name; these few live for the test.
        let find =
            |cx: &mut gpui::VisualTestContext, selector: String| cx.debug_bounds(selector.leak());
        let bounds = |cx: &mut gpui::VisualTestContext, selector: String| {
            find(cx, selector.clone()).unwrap_or_else(|| panic!("{selector} renders"))
        };
        let names = |cx: &mut gpui::VisualTestContext| {
            slugs.map(|(_, slug)| bounds(cx, format!("setting-theme-name-{slug}")).size.width)
        };
        let wide = names(cx);

        host.update(cx, |host, cx| {
            host.width = px(980.);
            cx.notify();
        });
        cx.run_until_parked();
        let inside = |inner: gpui::Bounds<gpui::Pixels>, outer: gpui::Bounds<gpui::Pixels>| {
            inner.left() >= outer.left() - px(0.5)
                && inner.right() <= outer.right() + px(0.5)
                && inner.top() >= outer.top() - px(0.5)
                && inner.bottom() <= outer.bottom() + px(0.5)
        };
        for (index, (kind, slug)) in slugs.into_iter().enumerate() {
            let tile = bounds(cx, format!("setting-{kind}-{slug}"));
            let name = bounds(cx, format!("setting-theme-name-{slug}"));
            assert!(
                inside(name, tile),
                "{slug}'s name {name:?} in its tile {tile:?}"
            );
            let floor = wide[index].min(crate::ui::settings::finishes::NAME_MIN);
            assert!(
                name.size.width >= floor - px(0.5),
                "{slug}'s name keeps at least {floor:?}: {:?}",
                name.size.width
            );
            // Free with 720,000 credits used holds neither Max finish nor
            // either earned one: those four, and only those, say what they
            // take.
            let locked = matches!(slug, "steel" | "olive" | "enamel" | "gilded");
            let needs = find(cx, format!("setting-theme-needs-{slug}"));
            assert_eq!(
                needs.is_some(),
                locked,
                "{slug} shows what it takes exactly while locked"
            );
            if let Some(needs) = needs {
                assert!(
                    inside(needs, tile),
                    "{slug}'s requirement {needs:?} in {tile:?}"
                );
                assert!(
                    needs.left() >= name.right() - px(0.5) && needs.top() < name.bottom(),
                    "{slug}'s requirement {needs:?} beside its name {name:?} on one line"
                );
            }
            let window = bounds(cx, format!("setting-theme-window-{slug}"));
            let send = bounds(cx, format!("setting-theme-send-{slug}"));
            assert!(
                inside(send, window),
                "{slug}'s send key {send:?} in {window:?}"
            );
        }
        // „Vergoldet“ gives way to „21M Guthabenpunkte“ but never vanishes.
        let gilded = slugs
            .iter()
            .position(|(_, slug)| *slug == "gilded")
            .expect("Gilded is a tile");
        let name = bounds(cx, "setting-theme-name-gilded".into());
        assert!(
            name.size.width < wide[gilded]
                && name.size.width >= crate::ui::settings::finishes::NAME_MIN - px(0.5),
            "„Vergoldet“ truncates to no less than its floor: {:?} of {:?}",
            name.size.width,
            wide[gilded]
        );
        crate::settings::discard_decrypted_cache();
    }

    #[gpui::test]
    fn appearance_theme_gallery_reconciles_vim_target_and_keeps_columns_in_bounds(
        cx: &mut TestAppContext,
    ) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        cx.update(crate::desktop::register_key_bindings);
        let settings = dropdown_screen(cx, true);
        struct NarrowHost {
            settings: Entity<SettingsScreen>,
        }
        impl Render for NarrowHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div()
                    .w(px(640.))
                    .h(px(800.))
                    .flex()
                    .flex_col()
                    .child(self.settings.clone())
            }
        }
        let (_host, cx) = cx.add_window_view(|_window, _cx| NarrowHost {
            settings: settings.clone(),
        });
        cx.simulate_resize(gpui::size(px(640.), px(800.)));
        cx.update(|window, app| {
            window.activate_window();
            app.set_reduce_motion(true);
        });
        settings.update(cx, |this, cx| {
            this.select_section(Section::Appearance, cx);
            this.toggle_theme_picker(cx);
        });
        cx.run_until_parked();

        // With Application Vim enabled at 640px wide, all 4 columns stay inside the viewport.
        let window_right = px(640.);
        let fourth = settings.read_with(cx, |this, _| this.theme_tiles[3]);
        let last = cx
            .debug_bounds(format!("setting-appearance-{}", fourth.as_str()).leak())
            .expect("fourth card renders");
        let gilded = cx
            .debug_bounds("setting-appearance-gilded")
            .expect("Gilded card renders");
        assert!(
            last.right() <= window_right,
            "4th column {fourth:?} stays within 640px viewport"
        );
        assert!(
            gilded.right() <= window_right,
            "4th column Gilded ({:?}) stays within 640px viewport",
            gilded.right()
        );

        // Collapsing while Vim targets a hidden card reconciles back to ThemeToggle.
        settings.update(cx, |this, cx| {
            this.application_vim.region = SettingsRegion::Pane;
            this.application_vim.target = Some(SettingsTarget::Appearance(
                AppearanceTarget::Theme(crate::ui::theme::Preference::System),
            ));
            this.toggle_theme_picker(cx);
            assert_eq!(
                this.application_vim.target,
                Some(SettingsTarget::Appearance(AppearanceTarget::ThemeToggle))
            );
        });
        crate::settings::discard_decrypted_cache();
    }

    /// A stalled or failed profile fetch must not take Sign out with it:
    /// the page header no longer has one.
    #[gpui::test]
    fn sign_out_renders_while_the_profile_is_loading(cx: &mut TestAppContext) {
        let (settings, cx) = dropdown_window(cx, false);
        settings.update(cx, |this, cx| {
            assert!(
                this.account.info.is_none(),
                "unreachable backend: no profile"
            );
            this.select_section(Section::Account, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("account-sign-out").is_some());
    }

    /// The "Add custom server" row is a Tab stop and opens the editor from
    /// the keyboard; the directory lives on the Apps page, not here.
    #[gpui::test]
    fn integrations_add_row_is_a_keyboard_tab_stop_and_directory_is_the_apps_page(
        cx: &mut TestAppContext,
    ) {
        let (settings, cx) = dropdown_window(cx, false);
        settings.update(cx, |this, cx| {
            this.select_section(Section::Integrations, cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("mcp-add").is_some(), "add row renders");
        let first = &maple_agent::agent::mcp_catalog()[0];
        assert_eq!(
            first.id, "notion",
            "the literal selector below tracks the first entry"
        );
        let first_card = "catalog-card-notion";
        assert!(
            cx.debug_bounds(first_card).is_none(),
            "the directory is not on Integrations"
        );
        assert!(
            cx.debug_bounds("catalog-see-all").is_some(),
            "the strip links to the Apps page"
        );
        // Tab out of the sidebar filter (tab 0) lands on the add row (tab 1);
        // Space presses it.
        cx.update(|window, app| {
            settings.update(app, |this, cx| {
                let handle = this.sidebar_filter.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            });
        });
        cx.simulate_keystrokes("tab space");
        cx.run_until_parked();
        settings.update(cx, |this, cx| {
            assert!(this.mcp_editor.is_some());
            this.mcp_editor = None;
            cx.notify();
        });
        cx.run_until_parked();
        let add = cx.debug_bounds("mcp-add").unwrap();
        cx.simulate_click(add.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        settings.update(cx, |this, _| assert!(this.mcp_editor.is_some()));
        // The form is a dialog over the page: the page does not move, and
        // Escape closes it.
        assert!(cx.debug_bounds("mcp-editor").is_some(), "dialog renders");
        assert_eq!(
            cx.debug_bounds("mcp-add").unwrap().origin,
            add.origin,
            "opening the dialog does not scroll the page"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        settings.update(cx, |this, _| assert!(this.mcp_editor.is_none()));
        assert!(cx.debug_bounds("mcp-editor").is_none());

        // The Apps page renders the directory with its search.
        settings.update(cx, |this, cx| {
            this.mcp_editor = None;
            this.select_section(Section::Apps, cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("catalog-search").is_some());
        assert!(cx.debug_bounds(first_card).is_some());
    }

    /// Former page names and moved controls still find their new section.
    #[gpui::test]
    fn sidebar_filter_matches_former_names_and_moved_controls(cx: &mut TestAppContext) {
        let _localization = crate::ui::i18n::TestLocalizationGuard::enable();
        crate::ui::i18n::apply_preference(Some("en"));
        let (settings, cx) = dropdown_window(cx, false);
        for (query, expected) in [
            ("privacy", Section::Account),
            ("usage", Section::Usage),
            ("mcp", Section::Integrations),
            ("acp", Section::Api),
            ("theme", Section::Appearance),
        ] {
            settings.update(cx, |this, cx| {
                this.sidebar_filter
                    .update(cx, |input, cx| input.set_text(query, cx));
            });
            cx.run_until_parked();
            settings.update(cx, |this, _| {
                assert!(
                    this.visible_sections().contains(&expected),
                    "{query:?} should surface {expected:?}, got {:?}",
                    this.visible_sections()
                );
            });
        }
    }
}
