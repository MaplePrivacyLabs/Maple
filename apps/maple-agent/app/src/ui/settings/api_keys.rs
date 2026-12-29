//! The API section: credits, this computer's Local API, and the account's
//! API keys. The backend only speaks Maple's encrypted transport, so other
//! applications reach it through the local endpoint with one of these keys.
//!
//! Credits and keys need a Pro, Max, or Team plan, like the web app's API
//! settings. The Local API card is on every plan: a key can belong to another
//! account, and a listener left on after a downgrade must still turn off.

use std::collections::HashMap;

use crate::ui::i18n::{UiText, tr};
use gpui::{
    Context, Div, Entity, Focusable, ScrollAnchor, ScrollHandle, SharedString, Window, div,
    prelude::*,
};

use super::{Section, SettingsScreen, SettingsTarget, activates};
use crate::backend::{MapleApiKey, MapleApiKeyCreated};
use crate::billing::{
    ApiKeyBillingItem, ApiKeyBillingList, BillingStatusExt, UpdateApiKeyCapsRequest,
};
use crate::ui::text_input::TextInput;
use crate::ui::theme;
use crate::ui::widgets;

const MAX_API_KEY_CAP_CREDITS: i64 = 1_000_000_000;

pub(super) fn format_usd_from_credits_f64(credits: f64, credits_per_usd: u32) -> String {
    let safe = if credits.is_finite() {
        credits.max(0.0)
    } else {
        0.0
    };
    let usd = safe / (credits_per_usd.max(1) as f64);
    if safe > 0.0 && usd < 0.01 {
        "<$0.01".to_string()
    } else {
        format!("${usd:.2}")
    }
}

pub(super) fn format_usd_from_credits(credits: i64, credits_per_usd: u32) -> String {
    format_usd_from_credits_f64(credits as f64, credits_per_usd)
}

pub(super) fn format_credits_as_usd_input(credits: Option<i64>, credits_per_usd: u32) -> String {
    match credits {
        None => String::new(),
        Some(0) => "0".to_string(),
        Some(c) => {
            let denom = credits_per_usd.max(1) as i64;
            if c % denom == 0 {
                (c / denom).to_string()
            } else {
                format!("{:.2}", c as f64 / denom as f64)
            }
        }
    }
}

pub(super) fn parse_usd_input_to_credits(
    raw: &str,
    credits_per_usd: u32,
) -> Result<Option<i64>, String> {
    let trimmed = raw.trim().trim_start_matches('$');
    if trimmed.is_empty() {
        return Ok(None);
    }
    let mut parts = trimmed.split('.');
    let whole_str = parts.next().unwrap_or("");
    let frac_str = parts.next();
    if parts.next().is_some()
        || whole_str.is_empty()
        || !whole_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("Enter a dollar amount like 50 or 12.50.".to_string());
    }
    let whole: i64 = whole_str
        .parse()
        .map_err(|_| "Amount is too large.".to_string())?;
    let frac_cents: i64 = match frac_str {
        None => 0,
        Some(f) if !f.is_empty() && f.len() <= 2 && f.bytes().all(|b| b.is_ascii_digit()) => {
            let parsed: i64 = f.parse().map_err(|_| "Invalid amount.".to_string())?;
            if f.len() == 1 { parsed * 10 } else { parsed }
        }
        Some(_) => {
            return Err("Use up to two decimal places (e.g. 12.50).".to_string());
        }
    };
    let cents = whole
        .checked_mul(100)
        .and_then(|v| v.checked_add(frac_cents))
        .ok_or_else(|| "Amount is too large.".to_string())?;
    let credits = cents
        .checked_mul(i64::from(credits_per_usd.max(1)))
        .map(|v| v / 100)
        .ok_or_else(|| "Amount is too large.".to_string())?;
    if !(0..=MAX_API_KEY_CAP_CREDITS).contains(&credits) {
        return Err("Cap exceeds the maximum allowed amount.".to_string());
    }
    Ok(Some(credits))
}

pub(super) fn build_api_key_label_map(keys: &[MapleApiKey]) -> HashMap<String, String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for key in keys {
        *counts.entry(key.name.as_str()).or_insert(0) += 1;
    }
    let mut labels = HashMap::new();
    for key in keys {
        let Some(id) = key.public_id.as_ref() else {
            continue;
        };
        let label = if key.revoked_at.is_some() {
            if counts.get(key.name.as_str()).copied().unwrap_or(0) > 1 {
                let short = &id[..id.len().min(8)];
                format!("{} (deleted · {short})", key.name)
            } else {
                format!("{} (deleted)", key.name)
            }
        } else {
            key.name.clone()
        };
        labels.insert(id.clone(), label);
    }
    labels
}

pub(super) fn resolve_api_key_label(id: &str, labels: Option<&HashMap<String, String>>) -> String {
    let short = &id[..id.len().min(8)];
    let Some(labels) = labels else {
        return format!("API key ({short})");
    };
    if let Some(label) = labels.get(id) {
        return label.clone();
    }
    format!("Deleted key ({short})")
}

const PROXY_DOCS_URL: &str = "https://maple.ai/docs/proxy";

/// Tab order down the pane. The Local API card's indexes sit between the
/// credits and the keys because that is where it is drawn.
#[cfg_attr(not(feature = "proxy"), allow(dead_code))]
pub(super) mod tab_order {
    pub const LEARN_MORE: isize = 15;
    pub const PLAN: isize = 16;
    pub const LOCAL_RETRY: isize = 17;
    pub const LOCAL_ENABLED: isize = 18;
    pub const LOCAL_COPY_URL: isize = 20;
    pub const LOCAL_SAVE_PORT: isize = 21;
    pub const LOCAL_PORT: isize = 22;
    pub const KEY_NAME: isize = 23;
    pub const KEY_CREATE: isize = 24;
    pub const KEY_COPY: isize = 25;
    pub const KEY_DONE: isize = 26;
    /// Every key row: rows tab in the order they are drawn.
    pub const KEY_ROW: isize = 27;
}

/// Controls on the API pane, other than the Local API card's, that
/// Application Vim can land on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ApiKeysTarget {
    LearnMore,
    SeePlans,
    BuyMore,
    Name,
    Create,
    DismissCreated,
    /// Delete (or confirm deleting) the key with this name.
    Delete(String),
    CancelDelete,
}

pub(super) struct ApiKeysState {
    pub(super) keys: Option<Vec<MapleApiKey>>,
    pub(super) billing: Option<ApiKeyBillingList>,
    pub(super) billing_error: Option<UiText>,
    pub(super) error: Option<UiText>,
    pub(super) name: Entity<TextInput>,
    pub(super) show_create_limits: bool,
    pub(super) create_total_cap: Entity<TextInput>,
    pub(super) create_monthly_cap: Entity<TextInput>,
    pub(super) creating: bool,
    /// The key just created, shown once until dismissed.
    pub(super) created: Option<MapleApiKeyCreated>,
    pub(super) pending_create_caps: Option<(String, UpdateApiKeyCapsRequest)>,
    pub(super) create_caps_error: Option<UiText>,
    /// Inline limits editor state for an existing key's `public_id`.
    pub(super) editing_limits_id: Option<String>,
    pub(super) edit_total_cap: Entity<TextInput>,
    pub(super) edit_monthly_cap: Entity<TextInput>,
    pub(super) saving_limits: bool,
    pub(super) limits_error: Option<UiText>,
    /// A key that can only be copied once must not appear below the fold, so
    /// creating one scrolls the keys card to the top of the pane.
    pub(super) card_anchor: ScrollAnchor,
    pub(super) reveal_card: bool,
    /// The key name awaiting delete confirmation.
    pub(super) confirm_delete: Option<String>,
    pub(super) deleting: Option<String>,
    pub(super) notice: Option<UiText>,
}

impl ApiKeysState {
    pub(super) fn new(
        application_vim_enabled: bool,
        application_focus: gpui::FocusHandle,
        pane_scroll: ScrollHandle,
        cx: &mut Context<SettingsScreen>,
    ) -> Self {
        let focus_name = application_focus.clone();
        let name = cx.new(move |cx| {
            TextInput::localized("settings-api-keys-key-name-for-example-cursor", cx)
                .with_tab_index(tab_order::KEY_NAME)
                .application_vim(application_vim_enabled)
                .on_application_escape(move |window, cx| window.focus(&focus_name, cx))
        });
        let make_cap_input = |placeholder: &'static str, cx: &mut Context<SettingsScreen>| {
            let focus = application_focus.clone();
            cx.new(move |cx| {
                TextInput::new(placeholder, cx)
                    .application_vim(application_vim_enabled)
                    .on_application_escape(move |window, cx| window.focus(&focus, cx))
            })
        };
        let create_total_cap = make_cap_input("Total cap USD (e.g. 50)", cx);
        let create_monthly_cap = make_cap_input("Monthly cap USD (e.g. 100)", cx);
        let edit_total_cap = make_cap_input("Total cap USD (blank = uncapped)", cx);
        let edit_monthly_cap = make_cap_input("Monthly cap USD (blank = uncapped)", cx);
        Self {
            keys: None,
            billing: None,
            billing_error: None,
            error: None,
            name,
            show_create_limits: false,
            create_total_cap,
            create_monthly_cap,
            creating: false,
            created: None,
            pending_create_caps: None,
            create_caps_error: None,
            editing_limits_id: None,
            edit_total_cap,
            edit_monthly_cap,
            saving_limits: false,
            limits_error: None,
            card_anchor: ScrollAnchor::for_handle(pane_scroll),
            reveal_card: false,
            confirm_delete: None,
            deleting: None,
            notice: None,
        }
    }
}

impl SettingsScreen {
    /// Whether the plan allows API keys. Unknown while billing loads, so
    /// the list is offered until the status says otherwise.
    pub(super) fn api_access(&self) -> Option<bool> {
        self.billing
            .status
            .as_ref()
            .map(|status| status.tier().has_api_access())
    }

    pub(super) fn load_api_keys(&self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call_presented(
            async move { backend.call_presented("list_api_keys", (&user_id,)).await },
            cx,
            |this, result, cx| {
                match result {
                    Ok(keys) => {
                        this.api_keys.keys = Some(keys);
                        this.api_keys.error = None;
                    }
                    Err(message) => this.api_keys.error = Some(message.into()),
                }
                if this.settings.application_vim_enabled {
                    this.reconcile_application_vim_target();
                }
                cx.notify();
            },
        );
        self.load_api_key_billing(cx);
    }

    pub(super) fn load_api_key_billing(&self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call_presented(
            async move {
                backend
                    .call_presented::<ApiKeyBillingList>("api_key_billing", (&user_id,))
                    .await
            },
            cx,
            |this, result, cx| {
                match result {
                    Ok(list) => {
                        this.api_keys.billing = Some(list);
                        this.api_keys.billing_error = None;
                    }
                    Err(message) => this.api_keys.billing_error = Some(message.into()),
                }
                cx.notify();
            },
        );
    }

    /// Everything on the pane, in the order it is drawn.
    pub(super) fn api_targets(&self) -> Vec<SettingsTarget> {
        let target = SettingsTarget::ApiKeys;
        let unlocked = self.api_access() != Some(false);
        let mut targets = vec![
            target(ApiKeysTarget::LearnMore),
            target(if unlocked {
                ApiKeysTarget::BuyMore
            } else {
                ApiKeysTarget::SeePlans
            }),
        ];
        #[cfg(feature = "proxy")]
        targets.extend(self.local_api_targets());
        if !unlocked {
            return targets;
        }
        targets.extend([target(ApiKeysTarget::Name), target(ApiKeysTarget::Create)]);
        if self.api_keys.created.is_some() {
            targets.push(target(ApiKeysTarget::DismissCreated));
        }
        for key in self.api_keys.keys.as_deref().unwrap_or_default() {
            if self.api_keys.confirm_delete.as_deref() == Some(key.name.as_str()) {
                targets.push(target(ApiKeysTarget::CancelDelete));
            }
            targets.push(target(ApiKeysTarget::Delete(key.name.clone())));
        }
        targets
    }

    pub(super) fn activate_api_keys_target(
        &mut self,
        target: ApiKeysTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            ApiKeysTarget::LearnMore => crate::ui::rich_text::open_link(PROXY_DOCS_URL),
            ApiKeysTarget::SeePlans | ApiKeysTarget::BuyMore => {
                self.navigate_to(Section::Billing, cx)
            }
            ApiKeysTarget::Name => {
                let handle = self.api_keys.name.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            }
            ApiKeysTarget::Create => self.create_api_key(cx),
            ApiKeysTarget::DismissCreated => self.dismiss_created_key(cx),
            ApiKeysTarget::Delete(name) => self.delete_api_key(&name, cx),
            ApiKeysTarget::CancelDelete => self.cancel_delete_key(cx),
        }
    }

    fn dismiss_created_key(&mut self, cx: &mut Context<Self>) {
        self.api_keys.created = None;
        self.reconcile_application_vim_target();
        cx.notify();
    }

    fn cancel_delete_key(&mut self, cx: &mut Context<Self>) {
        self.api_keys.confirm_delete = None;
        self.reconcile_application_vim_target();
        cx.notify();
    }

    pub(super) fn create_api_key(&mut self, cx: &mut Context<Self>) {
        if self.api_keys.creating {
            return;
        }
        let name = self.api_keys.name.read(cx).text();
        if let Err(message) = crate::backend::validate_api_key_name_presented(&name) {
            self.api_keys.notice = Some(crate::ui::host_errors::failure_text(&message));
            cx.notify();
            return;
        }
        let credits_per_usd = self
            .api_keys
            .billing
            .as_ref()
            .map(|b| b.credits_per_usd)
            .unwrap_or(1_000);
        let total_credits = match parse_usd_input_to_credits(
            &self.api_keys.create_total_cap.read(cx).text(),
            credits_per_usd,
        ) {
            Ok(v) => v,
            Err(err) => {
                self.api_keys.notice = Some(format!("Total cap: {err}").into());
                cx.notify();
                return;
            }
        };
        let monthly_credits = match parse_usd_input_to_credits(
            &self.api_keys.create_monthly_cap.read(cx).text(),
            credits_per_usd,
        ) {
            Ok(v) => v,
            Err(err) => {
                self.api_keys.notice = Some(format!("Monthly cap: {err}").into());
                cx.notify();
                return;
            }
        };
        let requested_caps = if total_credits.is_some() || monthly_credits.is_some() {
            Some(UpdateApiKeyCapsRequest {
                total_credits,
                monthly_credits,
            })
        } else {
            None
        };

        self.api_keys.creating = true;
        self.api_keys.notice = None;
        self.api_keys.created = None;
        self.api_keys.pending_create_caps = None;
        self.api_keys.create_caps_error = None;
        cx.notify();
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call_presented(
            async move {
                backend
                    .call_presented::<MapleApiKeyCreated>("create_api_key", (&user_id, name))
                    .await
            },
            cx,
            move |this, result, cx| {
                match result {
                    Ok(created) => {
                        if let Some(caps) = requested_caps {
                            if let Some(public_id) = created.public_id.clone() {
                                // Keep `creating = true` and hold off revealing the secret until
                                // the initial cap save settles (success or failure with retry).
                                this.save_created_key_caps(Some(created), public_id, caps, cx);
                                return;
                            }
                            this.api_keys.creating = false;
                            this.show_created_key(created, cx);
                            this.api_keys.create_caps_error = Some(
                                "Key created, but this server does not support spend limits yet."
                                    .into(),
                            );
                        } else {
                            this.api_keys.creating = false;
                            this.show_created_key(created, cx);
                        }
                    }
                    Err(message) => {
                        this.api_keys.creating = false;
                        this.api_keys.notice = Some(message.into());
                    }
                }
                this.reconcile_application_vim_target();
                cx.notify();
            },
        );
    }

    fn save_created_key_caps(
        &mut self,
        pending_created: Option<MapleApiKeyCreated>,
        public_id: String,
        caps: UpdateApiKeyCapsRequest,
        cx: &mut Context<Self>,
    ) {
        self.api_keys.saving_limits = true;
        self.api_keys.create_caps_error = None;
        self.api_keys.pending_create_caps = Some((public_id.clone(), caps.clone()));
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call_presented(
            async move {
                backend
                    .call_presented::<ApiKeyBillingItem>(
                        "update_api_key_caps",
                        (&user_id, public_id, caps),
                    )
                    .await
            },
            cx,
            move |this, result, cx| {
                this.api_keys.saving_limits = false;
                this.api_keys.creating = false;
                if let Some(created) = pending_created {
                    this.show_created_key(created, cx);
                }
                match result {
                    Ok(_) => {
                        this.api_keys.pending_create_caps = None;
                        this.api_keys.create_caps_error = None;
                        this.load_api_key_billing(cx);
                    }
                    Err(message) => {
                        this.api_keys.create_caps_error = Some(message.into());
                    }
                }
                this.reconcile_application_vim_target();
                cx.notify();
            },
        );
    }

    fn open_key_limits_editor(&mut self, public_id: String, cx: &mut Context<Self>) {
        let Some(billing) = self.api_keys.billing.as_ref() else {
            return;
        };
        let credits_per_usd = billing.credits_per_usd;
        let item = self.api_key_billing_item(&public_id).cloned();
        let total_str = format_credits_as_usd_input(
            item.as_ref().and_then(|i| i.caps.total_credits),
            credits_per_usd,
        );
        let monthly_str = format_credits_as_usd_input(
            item.as_ref().and_then(|i| i.caps.monthly_credits),
            credits_per_usd,
        );
        self.api_keys
            .edit_total_cap
            .update(cx, |input, cx| input.set_text(&total_str, cx));
        self.api_keys
            .edit_monthly_cap
            .update(cx, |input, cx| input.set_text(&monthly_str, cx));
        self.api_keys.editing_limits_id = Some(public_id);
        self.api_keys.confirm_delete = None;
        self.api_keys.limits_error = None;
        cx.notify();
    }

    fn save_key_limits(
        &mut self,
        public_id: String,
        override_caps: Option<UpdateApiKeyCapsRequest>,
        cx: &mut Context<Self>,
    ) {
        if self.api_keys.saving_limits {
            return;
        }
        let credits_per_usd = self
            .api_keys
            .billing
            .as_ref()
            .map(|b| b.credits_per_usd)
            .unwrap_or(1_000);
        let caps = match override_caps {
            Some(c) => c,
            None => {
                let total_credits = match parse_usd_input_to_credits(
                    &self.api_keys.edit_total_cap.read(cx).text(),
                    credits_per_usd,
                ) {
                    Ok(v) => v,
                    Err(err) => {
                        self.api_keys.limits_error = Some(format!("Total cap: {err}").into());
                        cx.notify();
                        return;
                    }
                };
                let monthly_credits = match parse_usd_input_to_credits(
                    &self.api_keys.edit_monthly_cap.read(cx).text(),
                    credits_per_usd,
                ) {
                    Ok(v) => v,
                    Err(err) => {
                        self.api_keys.limits_error = Some(format!("Monthly cap: {err}").into());
                        cx.notify();
                        return;
                    }
                };
                UpdateApiKeyCapsRequest {
                    total_credits,
                    monthly_credits,
                }
            }
        };

        self.api_keys.saving_limits = true;
        self.api_keys.limits_error = None;
        cx.notify();
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let edited_id = public_id.clone();
        self.call_presented(
            async move {
                if caps.total_credits.is_none() && caps.monthly_credits.is_none() {
                    backend
                        .call_presented::<()>("delete_api_key_caps", (&user_id, public_id))
                        .await
                } else {
                    backend
                        .call_presented::<ApiKeyBillingItem>(
                            "update_api_key_caps",
                            (&user_id, public_id, caps),
                        )
                        .await
                        .map(|_| ())
                }
            },
            cx,
            move |this, result, cx| {
                this.api_keys.saving_limits = false;
                let still_editing =
                    this.api_keys.editing_limits_id.as_deref() == Some(edited_id.as_str());
                match result {
                    Ok(()) => {
                        if still_editing {
                            this.api_keys.editing_limits_id = None;
                            this.api_keys.limits_error = None;
                        }
                        this.load_api_key_billing(cx);
                    }
                    Err(message) => {
                        if still_editing {
                            this.api_keys.limits_error = Some(message.into());
                        }
                    }
                }
                cx.notify();
            },
        );
    }

    fn api_key_billing_item(&self, public_id: &str) -> Option<&ApiKeyBillingItem> {
        self.api_keys
            .billing
            .as_ref()?
            .api_keys
            .iter()
            .find(|item| item.api_key_id == public_id)
    }

    fn show_created_key(&mut self, created: MapleApiKeyCreated, cx: &mut Context<Self>) {
        self.api_keys.name.update(cx, |input, cx| input.clear(cx));
        self.api_keys
            .create_total_cap
            .update(cx, |input, cx| input.clear(cx));
        self.api_keys
            .create_monthly_cap
            .update(cx, |input, cx| input.clear(cx));
        self.api_keys.show_create_limits = false;
        let listed = MapleApiKey {
            public_id: created.public_id.clone(),
            name: created.name.clone(),
            created_at: created.created_at.clone(),
            revoked_at: None,
        };
        self.api_keys
            .keys
            .get_or_insert_with(Vec::new)
            .insert(0, listed);
        self.api_keys.created = Some(created);
        self.api_keys.reveal_card = true;
    }

    /// First press asks for confirmation on the row; the second deletes.
    pub(super) fn delete_api_key(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.api_keys.deleting.is_some() {
            return;
        }
        if self.api_keys.confirm_delete.as_deref() != Some(name) {
            self.api_keys.confirm_delete = Some(name.to_string());
            self.reconcile_application_vim_target();
            cx.notify();
            return;
        }
        self.api_keys.confirm_delete = None;
        self.api_keys.deleting = Some(name.to_string());
        self.api_keys.notice = None;
        cx.notify();
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let name = name.to_string();
        let deleted_public_id = self
            .api_keys
            .keys
            .as_deref()
            .and_then(|keys| keys.iter().find(|key| key.name == name))
            .and_then(|key| key.public_id.clone());
        self.call_presented(
            async move {
                backend
                    .call_presented::<()>("delete_api_key", (&user_id, &name))
                    .await?;
                if let Some(ref pid) = deleted_public_id {
                    // Best-effort cap cleanup so revoked keys don't occupy cap-config slots;
                    // historical spend rollups remain retained.
                    let _ = backend
                        .call_presented::<()>("delete_api_key_caps", (&user_id, pid.clone()))
                        .await;
                }
                Ok((name, deleted_public_id))
            },
            cx,
            |this, result, cx| {
                this.api_keys.deleting = None;
                match result {
                    Ok((name, deleted_public_id)) => {
                        if let Some(keys) = this.api_keys.keys.as_mut() {
                            keys.retain(|key| key.name != name);
                        }
                        if this
                            .api_keys
                            .created
                            .as_ref()
                            .is_some_and(|created| created.name == name)
                        {
                            this.api_keys.created = None;
                            this.api_keys.pending_create_caps = None;
                            this.api_keys.create_caps_error = None;
                        }
                        if let Some(ref pid) = deleted_public_id {
                            if this.api_keys.editing_limits_id.as_deref() == Some(pid.as_str()) {
                                this.api_keys.editing_limits_id = None;
                                this.api_keys.limits_error = None;
                            }
                            if this
                                .api_keys
                                .pending_create_caps
                                .as_ref()
                                .is_some_and(|(pending_id, _)| pending_id == pid)
                            {
                                this.api_keys.pending_create_caps = None;
                                this.api_keys.create_caps_error = None;
                            }
                            this.load_api_key_billing(cx);
                        }
                    }
                    Err(message) => this.api_keys.notice = Some(message.into()),
                }
                this.reconcile_application_vim_target();
                cx.notify();
            },
        );
    }

    /// A key handler that presses a tab stop on Enter or Space, as a click
    /// does.
    pub(super) fn on_press_key(
        press: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl Fn(&gpui::KeyDownEvent, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
            if activates(event) {
                cx.stop_propagation();
                press(this, cx);
            }
        })
    }

    pub(super) fn render_api_pane(&self, cx: &mut Context<Self>) -> Div {
        let unlocked = self.api_access() != Some(false);
        let pane = div().flex().flex_col().gap_4();
        #[cfg(not(feature = "acp"))]
        let pane = pane.child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap_4()
                .child(super::section_title(&tr("settings-section-api")))
                .child(self.page_refresh_button("developer-refresh", cx)),
        );
        let pane = pane.child(self.render_api_intro(cx)).child(if unlocked {
            self.render_credits_strip(cx)
        } else {
            self.render_api_upgrade(cx)
        });
        #[cfg(feature = "proxy")]
        let pane = pane.child(self.render_local_api_card(cx));
        pane.when(unlocked, |pane| pane.child(self.render_api_keys_card(cx)))
    }

    fn render_api_intro(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_wrap()
            .items_baseline()
            .gap_x_1p5()
            .text_sm()
            .text_color(gpui::rgb(theme::text_secondary()))
            .child(tr("settings-api-intro"))
            .child(
                self.application_target(
                    || SettingsTarget::ApiKeys(ApiKeysTarget::LearnMore),
                    div()
                        .id("api-learn-more")
                        .role(gpui::Role::Link)
                        .aria_label(tr("settings-api-learn-more"))
                        .text_color(gpui::rgb(theme::link()))
                        .focus_visible(widgets::focus_ring)
                        .hover(|style| style.underline().cursor_pointer())
                        .tab_index(tab_order::LEARN_MORE)
                        .on_click(|_, _, _| crate::ui::rich_text::open_link(PROXY_DOCS_URL))
                        .on_key_down(Self::on_press_key(
                            |_, _| crate::ui::rich_text::open_link(PROXY_DOCS_URL),
                            cx,
                        ))
                        .flex()
                        .items_center()
                        .gap_0p5()
                        .child(tr("settings-local-api-learn-more"))
                        .child(widgets::external_mark(theme::link())),
                ),
            )
    }

    fn render_api_upgrade(&self, cx: &mut Context<Self>) -> Div {
        let see_plans = |this: &mut Self, cx: &mut Context<Self>| {
            this.navigate_to(Section::Billing, cx);
        };
        widgets::card_row()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(super::setting_copy(
                tr("settings-api-keys-unlock-api-access"),
                tr("settings-api-keys-api-keys-and-credits-come-with-the-pro-max-and-team-plans"),
            ))
            .child(
                self.application_target(
                    || SettingsTarget::ApiKeys(ApiKeysTarget::SeePlans),
                    widgets::default_button("api-keys-see-plans")
                        .py_1p5()
                        .tab_index(tab_order::PLAN)
                        .on_click(cx.listener(move |this, _, _, cx| see_plans(this, cx)))
                        .on_key_down(Self::on_press_key(see_plans, cx))
                        .child(tr("settings-api-keys-see-plans"))
                        .child(widgets::navigate_mark(theme::text_on_default_button())),
                ),
            )
    }

    fn render_credits_strip(&self, cx: &mut Context<Self>) -> Div {
        let buy_more = |this: &mut Self, cx: &mut Context<Self>| {
            this.navigate_to(Section::Billing, cx);
        };
        widgets::card_row()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(super::setting_copy(
                tr("settings-api-keys-api-credits"),
                self.billing.credits.balance_label(),
            ))
            .child(
                self.application_target(
                    || SettingsTarget::ApiKeys(ApiKeysTarget::BuyMore),
                    widgets::secondary_button("api-keys-buy-more")
                        .py_1p5()
                        .tab_index(tab_order::PLAN)
                        .on_click(cx.listener(move |this, _, _, cx| buy_more(this, cx)))
                        .on_key_down(Self::on_press_key(buy_more, cx))
                        .child(tr("settings-api-keys-buy-more"))
                        .child(widgets::navigate_mark(theme::text_primary())),
                ),
            )
    }

    fn render_api_keys_card(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let mut rows = vec![self.render_key_form(cx).into_any_element()];
        if let Some(created) = &self.api_keys.created {
            rows.push(self.render_created_key(created, cx).into_any_element());
        }
        if let Some(billing_err) = &self.api_keys.billing_error {
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(gpui::rgb(theme::status_error()))
                            .child(billing_err.clone()),
                    )
                    .child(
                        widgets::secondary_button("api-keys-retry-billing")
                            .py_1()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.api_keys.billing_error = None;
                                this.load_api_key_billing(cx);
                                cx.notify();
                            }))
                            .child(tr("settings-refresh")),
                    )
                    .into_any_element(),
            );
        }
        let placeholder = |text: String| {
            div()
                .text_sm()
                .text_color(gpui::rgb(theme::text_faint()))
                .child(text)
                .into_any_element()
        };
        match self.api_keys.keys.as_deref() {
            Some([]) => rows.push(placeholder(
                tr("settings-api-keys-no-api-keys-yet").to_string(),
            )),
            Some(keys) => rows.extend(keys.iter().map(|key| self.render_key_row(key, cx))),
            None => rows.push(placeholder(match &self.api_keys.error {
                Some(message) => message.resolve().to_string(),
                None => tr("settings-api-keys-loading-keys").to_string(),
            })),
        }
        widgets::card_stack(rows)
            .id("api-keys-card")
            .anchor_scroll(Some(self.api_keys.card_anchor.clone()))
    }

    fn render_key_form(&self, cx: &mut Context<Self>) -> Div {
        let creating = self.api_keys.creating;
        let show_limits = self.api_keys.show_create_limits;
        let has_typed_limits = !self
            .api_keys
            .create_total_cap
            .read(cx)
            .text_ref()
            .trim()
            .is_empty()
            || !self
                .api_keys
                .create_monthly_cap
                .read(cx)
                .text_ref()
                .trim()
                .is_empty();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(super::setting_copy(
                tr("settings-api-keys-api-keys"),
                tr("settings-api-key-per-app-help"),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().flex_1().min_w_0().child(self.application_target(
                        || SettingsTarget::ApiKeys(ApiKeysTarget::Name),
                        widgets::input_frame().child(self.api_keys.name.clone()),
                    )))
                    .child(
                        self.application_target(
                            || SettingsTarget::ApiKeys(ApiKeysTarget::Create),
                            widgets::default_button("api-keys-create")
                                .flex_none()
                                .py_1p5()
                                .tab_index(tab_order::KEY_CREATE)
                                .when(creating, |el| el.opacity(0.6))
                                .when(!creating, |el| {
                                    el.on_click(cx.listener(|this, _, _, cx| {
                                        this.create_api_key(cx);
                                    }))
                                })
                                .on_key_down(Self::on_press_key(Self::create_api_key, cx))
                                .child(if creating {
                                    tr("settings-api-keys-creating")
                                } else {
                                    tr("settings-api-keys-create-key")
                                }),
                        ),
                    ),
            )
            .child(
                div().flex().items_center().justify_between().child(
                    widgets::ghost_button("api-keys-toggle-create-limits")
                        .py_1()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.api_keys.show_create_limits = !this.api_keys.show_create_limits;
                            cx.notify();
                        }))
                        .child(if show_limits {
                            "Hide spend limits"
                        } else if has_typed_limits {
                            "Spend limits (optional · Custom)"
                        } else {
                            "Spend limits (optional · Uncapped)"
                        }),
                ),
            )
            .when(show_limits, |form| {
                form.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_3()
                        .rounded(theme::RADIUS_SM)
                        .bg(gpui::rgb(theme::bg_code_block()))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    div().flex_1().min_w_0().child(
                                        widgets::input_frame()
                                            .child(self.api_keys.create_total_cap.clone()),
                                    ),
                                )
                                .child(
                                    div().flex_1().min_w_0().child(
                                        widgets::input_frame()
                                            .child(self.api_keys.create_monthly_cap.clone()),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(gpui::rgb(theme::text_muted()))
                                .child(tr("settings-api-keys-limits-footnote")),
                        ),
                )
            })
            .when_some(self.api_keys.notice.clone(), |form, notice| {
                form.child(
                    div()
                        .text_xs()
                        .text_color(gpui::rgb(theme::status_error()))
                        .child(notice),
                )
            })
    }

    fn render_created_key(&self, created: &MapleApiKeyCreated, cx: &mut Context<Self>) -> Div {
        let key = SharedString::from(created.key.clone());
        let clipboard_key = key.clone();
        let retry_pending = self.api_keys.pending_create_caps.clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(super::setting_copy(
                self.messages.get("settings-api-key-ready", [("name", created.name.clone().into())]),
                tr("settings-api-keys-copy-the-key-now-for-your-privacy-it-is-not-stored-anywhere-you-c"),
            ))
            .when_some(self.api_keys.create_caps_error.clone(), |panel, err| {
                panel.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(gpui::rgb(theme::status_error()))
                                .child(err),
                        )
                        .when_some(retry_pending.clone(), |row, (pid, caps)| {
                            let saving_limits = self.api_keys.saving_limits;
                            row.child(
                                widgets::secondary_button("api-keys-retry-create-caps")
                                    .py_1()
                                    .when(saving_limits, |el| el.opacity(0.6))
                                    .when(!saving_limits, |el| {
                                        el.on_click(cx.listener(move |this, _, _, cx| {
                                            this.save_created_key_caps(
                                                None,
                                                pid.clone(),
                                                caps.clone(),
                                                cx,
                                            );
                                        }))
                                    })
                                    .child(tr("settings-api-keys-retry-limits")),
                            )
                        }),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_1p5()
                            .rounded(theme::RADIUS_SM)
                            .bg(gpui::rgb(theme::bg_code_block()))
                            .border_1()
                            .border_color(gpui::rgb(theme::accent()))
                            .text_sm()
                            .font_family(crate::assets::FONT_MONO)
                            .text_color(gpui::rgb(theme::text_primary()))
                            .child(key.clone()),
                    )
                    .child(
                        widgets::copy_button(
                            "api-keys-copy-created",
                            key,
                            None,
                            Some(cx.entity_id()),
                        )
                        .tab_index(tab_order::KEY_COPY)
                        .on_key_down(Self::on_press_key(
                            move |_, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    clipboard_key.to_string(),
                                ));
                            },
                            cx,
                        )),
                    )
                    .child(
                        self.application_target(
                            || SettingsTarget::ApiKeys(ApiKeysTarget::DismissCreated),
                            widgets::secondary_button("api-keys-dismiss-created")
                                .py_1p5()
                                .tab_index(tab_order::KEY_DONE)
                                .when(self.api_keys.saving_limits, |el| el.opacity(0.6))
                                .when(!self.api_keys.saving_limits, |el| {
                                    el.on_click(cx.listener(|this, _, _, cx| {
                                        this.dismiss_created_key(cx);
                                    }))
                                    .on_key_down(Self::on_press_key(Self::dismiss_created_key, cx))
                                })
                                .child(tr("settings-api-keys-done")),
                        ),
                    ),
            )
    }

    fn render_key_row(&self, key: &MapleApiKey, cx: &mut Context<Self>) -> gpui::AnyElement {
        let confirming = self.api_keys.confirm_delete.as_deref() == Some(key.name.as_str());
        let deleting = self.api_keys.deleting.as_deref() == Some(key.name.as_str());
        let delete_id = SharedString::from(format!("api-key-delete-{}", key.name));
        let delete = {
            let name = key.name.clone();
            move |this: &mut Self, cx: &mut Context<Self>| this.delete_api_key(&name, cx)
        };
        // A quiet icon at rest; the pill only appears once it asks to confirm.
        let delete_button = if confirming || deleting {
            widgets::danger_button(delete_id)
                .py_1p5()
                .when(deleting, |el| el.opacity(0.6))
                .child(if deleting {
                    tr("settings-api-keys-deleting")
                } else {
                    tr("settings-api-keys-confirm-delete")
                })
        } else {
            widgets::icon_button(
                delete_id,
                "trash-2",
                tr("settings-api-delete-key"),
                widgets::ROW_ICON,
                theme::text_muted(),
            )
            .aria_label(self.messages.get(
                "settings-api-delete-key-name",
                [("name", key.name.clone().into())],
            ))
        };
        let saving_limits = self.api_keys.saving_limits;
        let delete_button = self.application_target(
            {
                let name = key.name.clone();
                move || SettingsTarget::ApiKeys(ApiKeysTarget::Delete(name))
            },
            delete_button
                .tab_index(tab_order::KEY_ROW)
                .when(saving_limits && !deleting, |el| el.opacity(0.5))
                .when(!deleting && !saving_limits, |el| {
                    let press = delete.clone();
                    el.on_click(cx.listener(move |this, _, _, cx| press(this, cx)))
                        .on_key_down(Self::on_press_key(delete, cx))
                }),
        );
        let billing = key
            .public_id
            .as_deref()
            .and_then(|id| self.api_key_billing_item(id));
        let credits_per_usd = self
            .api_keys
            .billing
            .as_ref()
            .map(|b| b.credits_per_usd)
            .unwrap_or(1_000);
        let editing_limits = key
            .public_id
            .as_deref()
            .is_some_and(|id| self.api_keys.editing_limits_id.as_deref() == Some(id));

        let billing_loaded = self.api_keys.billing.is_some();

        let actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .when_some(
                key.public_id.clone().filter(|_| !confirming),
                |actions, pid| {
                    let id = SharedString::from(format!("api-key-limits-{pid}"));
                    let limits_enabled = billing_loaded && !saving_limits;
                    actions.child(
                        widgets::secondary_button(id)
                            .py_1()
                            .when(!limits_enabled, |el| el.opacity(0.5))
                            .when(limits_enabled, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    if this.api_keys.editing_limits_id.as_deref()
                                        == Some(pid.as_str())
                                    {
                                        this.api_keys.editing_limits_id = None;
                                        this.api_keys.limits_error = None;
                                        cx.notify();
                                    } else {
                                        this.open_key_limits_editor(pid.clone(), cx);
                                    }
                                }))
                            })
                            .child(tr("settings-api-keys-limits")),
                    )
                },
            )
            .when(confirming, |actions| {
                actions.child(
                    self.application_target(
                        || SettingsTarget::ApiKeys(ApiKeysTarget::CancelDelete),
                        widgets::ghost_button("api-key-cancel-delete")
                            .py_1p5()
                            .tab_index(tab_order::KEY_ROW)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cancel_delete_key(cx);
                            }))
                            .on_key_down(Self::on_press_key(Self::cancel_delete_key, cx))
                            .child(tr("settings-password-cancel")),
                    ),
                )
            })
            .child(delete_button);

        let created_line = self
            .messages
            .get(
                "settings-api-key-created",
                [(
                    "date",
                    super::account::member_since(&key.created_at, &self.messages)
                        .to_string()
                        .into(),
                )],
            )
            .to_string();

        let status_summary: Option<String> = if key.public_id.is_some()
            && self.api_keys.billing.is_some()
        {
            let monthly = billing.map(|b| b.spend.monthly_credits).unwrap_or(0);
            let total = billing.map(|b| b.spend.total_credits).unwrap_or(0);
            let last_used = match billing.and_then(|b| b.last_used_at.as_deref()) {
                Some(ts) => format!(
                    "Last used {}",
                    super::account::member_since(ts, &self.messages)
                ),
                None => "No billed use yet".to_string(),
            };
            let cap_note = match billing {
                Some(b) if b.cap_exceeded_reason.as_deref() == Some("api_key_paused") => {
                    "Paused ($0 cap)".to_string()
                }
                Some(b) if b.cap_exceeded_reason.is_some() => "Cap reached".to_string(),
                Some(b) if b.caps.monthly_credits.is_some() || b.caps.total_credits.is_some() => {
                    let mut parts = Vec::new();
                    if let Some(m) = b.caps.monthly_credits {
                        parts.push(format!(
                            "Monthly cap {}",
                            format_usd_from_credits(m, credits_per_usd)
                        ));
                    }
                    if let Some(t) = b.caps.total_credits {
                        parts.push(format!(
                            "Total cap {}",
                            format_usd_from_credits(t, credits_per_usd)
                        ));
                    }
                    parts.join(" · ")
                }
                _ => "Uncapped".to_string(),
            };
            Some(format!(
                "{last_used} · {} ({monthly} cr) this mo · {} ({total} cr) total · {cap_note}",
                format_usd_from_credits(monthly, credits_per_usd),
                format_usd_from_credits(total, credits_per_usd),
            ))
        } else {
            None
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
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .min_w_0()
                            .child(super::setting_copy(&key.name, created_line))
                            .when_some(status_summary, |col, summary| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(gpui::rgb(theme::text_muted()))
                                        .child(summary),
                                )
                            }),
                    )
                    .child(actions),
            )
            .when_some(
                key.public_id.clone().filter(|_| editing_limits),
                |row, pid| {
                    let pid_save = pid.clone();
                    let pid_pause = pid.clone();
                    let pid_clear = pid.clone();
                    row.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .p_3()
                            .rounded(theme::RADIUS_SM)
                            .bg(gpui::rgb(theme::bg_code_block()))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            widgets::input_frame()
                                                .child(self.api_keys.edit_total_cap.clone()),
                                        ),
                                    )
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            widgets::input_frame()
                                                .child(self.api_keys.edit_monthly_cap.clone()),
                                        ),
                                    ),
                            )
                            .when_some(self.api_keys.limits_error.clone(), |panel, err| {
                                panel.child(
                                    div()
                                        .text_xs()
                                        .text_color(gpui::rgb(theme::status_error()))
                                        .child(err),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                widgets::secondary_button(SharedString::from(
                                                    format!("api-key-pause-{pid}"),
                                                ))
                                                .py_1()
                                                .when(!saving_limits, |el| {
                                                    let preserved_monthly = billing
                                                        .and_then(|b| b.caps.monthly_credits);
                                                    el.on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.save_key_limits(
                                                                pid_pause.clone(),
                                                                Some(UpdateApiKeyCapsRequest {
                                                                    total_credits: Some(0),
                                                                    monthly_credits:
                                                                        preserved_monthly,
                                                                }),
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                })
                                                .child(tr("settings-api-keys-pause-zero")),
                                            )
                                            .child(
                                                widgets::ghost_button(SharedString::from(format!(
                                                    "api-key-clear-caps-{pid}"
                                                )))
                                                .py_1()
                                                .when(!saving_limits, |el| {
                                                    el.on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.save_key_limits(
                                                                pid_clear.clone(),
                                                                Some(UpdateApiKeyCapsRequest {
                                                                    total_credits: None,
                                                                    monthly_credits: None,
                                                                }),
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                })
                                                .child(tr("settings-api-keys-remove-limits")),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                widgets::ghost_button(SharedString::from(format!(
                                                    "api-key-cancel-caps-{pid}"
                                                )))
                                                .py_1()
                                                .when(saving_limits, |el| el.opacity(0.6))
                                                .when(!saving_limits, |el| {
                                                    el.on_click(cx.listener(|this, _, _, cx| {
                                                        this.api_keys.editing_limits_id = None;
                                                        this.api_keys.limits_error = None;
                                                        cx.notify();
                                                    }))
                                                })
                                                .child(tr("settings-settings-cancel")),
                                            )
                                            .child(
                                                widgets::default_button(SharedString::from(
                                                    format!("api-key-save-caps-{pid}"),
                                                ))
                                                .py_1()
                                                .when(saving_limits, |el| el.opacity(0.6))
                                                .when(!saving_limits, |el| {
                                                    el.on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.save_key_limits(
                                                                pid_save.clone(),
                                                                None,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                })
                                                .child(tr("settings-api-keys-save-limits")),
                                            ),
                                    ),
                            ),
                    )
                },
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext, TestAppContext};

    fn screen(cx: &mut TestAppContext) -> Entity<SettingsScreen> {
        cx.executor().allow_parking();
        let backend = std::sync::Arc::new(
            crate::backend::AgentBackend::for_test("http://127.0.0.1:9".into(), String::new())
                .expect("test backend"),
        );
        cx.new(|cx| {
            SettingsScreen::new(
                backend.clone(),
                backend,
                "user".into(),
                crate::settings::AppSettings::default(),
                crate::shortcuts::ShortcutSnapshot {
                    generation: 1,
                    rows: Vec::new(),
                    last_error: None,
                    compatibility_warning: None,
                },
                Section::Api,
                cx,
            )
        })
    }

    #[gpui::test]
    fn typed_name_validation_follows_locale_without_losing_input(cx: &mut TestAppContext) {
        let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
        let settings = screen(cx);
        settings.update(cx, |this, cx| {
            let name = "x".repeat(crate::backend::MAX_API_KEY_NAME_LENGTH + 1);
            this.api_keys
                .name
                .update(cx, |input, cx| input.set_text(&name, cx));
            this.create_api_key(cx);
            assert!(!this.api_keys.creating);
            let notice = this.api_keys.notice.as_ref().expect("invalid key name");
            crate::ui::i18n::apply_preference(Some("en"));
            let english = notice.resolve();
            assert!(english.contains("key name"));
            crate::ui::i18n::apply_preference(Some("es"));
            assert_ne!(notice.resolve(), english);
            crate::ui::i18n::apply_preference(Some("en"));
            assert_eq!(notice.resolve(), english);
            assert_eq!(this.api_keys.name.read(cx).text(), name);
        });
    }

    #[gpui::test]
    fn a_new_key_is_listed_first_and_scrolled_into_view(cx: &mut TestAppContext) {
        let settings = screen(cx);
        settings.update(cx, |this, cx| {
            this.api_keys.keys = Some(vec![MapleApiKey {
                public_id: None,
                name: "older".into(),
                created_at: "2026-10-07T12:00:00Z".into(),
                revoked_at: None,
            }]);
            this.api_keys
                .name
                .update(cx, |input, cx| input.set_text("Cursor", cx));
            this.show_created_key(
                MapleApiKeyCreated {
                    public_id: Some("0b9d6c3e-5f0a-4d43-9a39-2f7c41d1c0aa".into()),
                    name: "Cursor".into(),
                    key: "key".into(),
                    created_at: "2026-11-04T12:00:00Z".into(),
                },
                cx,
            );
            assert_eq!(this.api_keys.keys.as_ref().unwrap()[0].name, "Cursor");
            assert!(this.api_keys.reveal_card);
            assert_eq!(this.api_keys.name.read(cx).text_ref(), "");
        });
    }

    #[gpui::test]
    fn targets_run_down_the_page_with_the_local_api_before_the_keys(cx: &mut TestAppContext) {
        let settings = screen(cx);
        settings.update(cx, |this, _| {
            this.api_keys.keys = Some(vec![MapleApiKey {
                public_id: None,
                name: "Cursor".into(),
                created_at: "2026-11-04T12:00:00Z".into(),
                revoked_at: None,
            }]);
            this.api_keys.confirm_delete = Some("Cursor".into());
            let target = SettingsTarget::ApiKeys;
            let targets = this.api_targets();
            let position = |wanted: SettingsTarget| {
                targets
                    .iter()
                    .position(|target| *target == wanted)
                    .expect("target on the page")
            };
            assert_eq!(targets[0], target(ApiKeysTarget::LearnMore));
            assert_eq!(targets[1], target(ApiKeysTarget::BuyMore));
            assert!(position(target(ApiKeysTarget::Name)) > 1);
            assert!(
                position(target(ApiKeysTarget::CancelDelete))
                    < position(target(ApiKeysTarget::Delete("Cursor".into())))
            );
            assert_eq!(
                targets.last(),
                Some(&target(ApiKeysTarget::Delete("Cursor".into())))
            );
        });
    }

    #[test]
    fn parse_and_format_usd_cap_inputs() {
        assert_eq!(parse_usd_input_to_credits("", 1_000).unwrap(), None);
        assert_eq!(parse_usd_input_to_credits("   ", 1_000).unwrap(), None);
        assert_eq!(parse_usd_input_to_credits("0", 1_000).unwrap(), Some(0));
        assert_eq!(parse_usd_input_to_credits("$0", 1_000).unwrap(), Some(0));
        assert_eq!(
            parse_usd_input_to_credits("50", 1_000).unwrap(),
            Some(50_000)
        );
        assert_eq!(
            parse_usd_input_to_credits("$12.50", 1_000).unwrap(),
            Some(12_500)
        );
        assert_eq!(
            parse_usd_input_to_credits("12.5", 1_000).unwrap(),
            Some(12_500)
        );
        assert!(parse_usd_input_to_credits("-5", 1_000).is_err());
        assert!(parse_usd_input_to_credits("12.345", 1_000).is_err());
        assert!(parse_usd_input_to_credits("abc", 1_000).is_err());

        assert_eq!(format_usd_from_credits(0, 1_000), "$0.00");
        assert_eq!(format_usd_from_credits(5, 1_000), "<$0.01");
        assert_eq!(format_usd_from_credits(12_500, 1_000), "$12.50");
        assert_eq!(format_usd_from_credits_f64(0.0, 1_000), "$0.00");
        assert_eq!(format_usd_from_credits_f64(0.04, 1_000), "<$0.01");
        assert_eq!(format_usd_from_credits_f64(0.25, 1_000), "<$0.01");
        assert_eq!(format_usd_from_credits_f64(12.5, 1_000), "$0.01");
        assert_eq!(format_usd_from_credits_f64(12_500.0, 1_000), "$12.50");
        assert_eq!(format_usd_from_credits_f64(-1.0, 1_000), "$0.00");
        assert_eq!(format_usd_from_credits_f64(f64::NAN, 1_000), "$0.00");
        assert_eq!(format_usd_from_credits_f64(f64::INFINITY, 1_000), "$0.00");
        assert_eq!(format_credits_as_usd_input(None, 1_000), "");
        assert_eq!(format_credits_as_usd_input(Some(0), 1_000), "0");
        assert_eq!(format_credits_as_usd_input(Some(50_000), 1_000), "50");
        assert_eq!(format_credits_as_usd_input(Some(12_500), 1_000), "12.50");
    }

    #[test]
    fn api_key_labels_disambiguate_reused_deleted_names() {
        let keys = vec![
            MapleApiKey {
                public_id: Some("11111111-1111-1111-1111-111111111111".into()),
                name: "CI".into(),
                created_at: "2026-12-19T00:00:00Z".into(),
                revoked_at: None,
            },
            MapleApiKey {
                public_id: Some("22222222-2222-2222-2222-222222222222".into()),
                name: "CI".into(),
                created_at: "2026-12-01T00:00:00Z".into(),
                revoked_at: Some("2026-12-10T00:00:00Z".into()),
            },
            MapleApiKey {
                public_id: Some("33333333-3333-3333-3333-333333333333".into()),
                name: "OldBot".into(),
                created_at: "2026-11-01T00:00:00Z".into(),
                revoked_at: Some("2026-11-15T00:00:00Z".into()),
            },
        ];
        let labels = build_api_key_label_map(&keys);
        assert_eq!(
            resolve_api_key_label("11111111-1111-1111-1111-111111111111", Some(&labels)),
            "CI"
        );
        assert_eq!(
            resolve_api_key_label("22222222-2222-2222-2222-222222222222", Some(&labels)),
            "CI (deleted · 22222222)"
        );
        assert_eq!(
            resolve_api_key_label("33333333-3333-3333-3333-333333333333", Some(&labels)),
            "OldBot (deleted)"
        );
        assert_eq!(
            resolve_api_key_label("44444444-4444-4444-4444-444444444444", Some(&labels)),
            "Deleted key (44444444)"
        );
        assert_eq!(
            resolve_api_key_label("44444444-4444-4444-4444-444444444444", None),
            "API key (44444444)"
        );
    }
}
