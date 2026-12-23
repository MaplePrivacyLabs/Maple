//! The gpui desktop window: login/chat routing, window state, and the
//! event pump that forwards agent service events into the active chat
//! screen. Compiled only with the `desktop` feature.

use std::{path::PathBuf, sync::Arc};

use gpui::{
    App, Bounds, Context, Entity, Pixels, Render, Size, Window, WindowBounds, WindowOptions,
    actions, div, point, prelude::*, px, size,
};

actions!(maple_app, [QuitApp, Hide, HideOthers, ShowAll]);

use crate::backend::AgentBackend;
use crate::ui;
use crate::ui::chat::computers::{
    BulkTaskDeleteRequest, Computer, Destination, Navigate, NavigationChanged,
    ProjectRenameRequest, ProjectTarget, TaskAction, TaskActionRequest,
};
use crate::ui::chat::{ChatScreen, LoggedOut, SignOutFailed};
use crate::ui::i18n::{UiText, tr, tr_args};
use crate::ui::login::{LoginScreen, LoginSucceeded};
use crate::ui::settings::{
    AccountDeleted, Section, SettingsClosed, SettingsScreen, ShortcutSettingsChange,
    ShortcutSettingsRequested, SignOutRequested,
};
use crate::ui::titlebar::TitleBar;

mod bulk_delete;
mod remote_updates;

enum Screen {
    /// Construction placeholder. `run` replaces it before the first paint
    /// with the chat screen (saved sign-in) or the login form.
    Restoring,
    StoreGate(Entity<ui::store_gate::StoreGate>),
    Login(Entity<LoginScreen>),
    Chat(Entity<ChatScreen>),
    Settings(Entity<SettingsScreen>),
    /// A signed-in account on the Free plan, which Maple Work does not
    /// support. It replaces the chat rather than covering it, so nothing
    /// beneath can take input. The local chat stays alive for Sign out
    /// and for a paid reading to return to.
    PlanGate(Entity<ui::plan_gate::PlanGate>),
}

/// When a plan is re-read on returning to the window without the gate up.
/// With the gate up, every return checks: the user may have just paid.
const PLAN_RECHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The billing reading behind [`Screen::PlanGate`] for the signed-in account.
#[derive(Default)]
struct PlanCheck {
    /// Bumped per request; only the newest reading applies.
    seq: u64,
    pending: bool,
    /// The plan's tier as last read, here or by Settings while it was open;
    /// `None` until a reading names a plan.
    tier: Option<crate::billing::PlanTier>,
    /// When the request behind `tier` started, to order answers with
    /// Settings' own.
    asked: u64,
    /// The account `tier` was read for: a store that opens for another
    /// account starts without it.
    account: Option<String>,
    answered_at: Option<std::time::Instant>,
    /// The window's activation as of the last render, to notice a return.
    window_active: bool,
    task: Option<gpui::Task<()>>,
}

impl PlanCheck {
    /// Drop the request on its way, keeping the reading held and whose it is.
    fn cancel(&mut self) {
        self.pending = false;
        self.answered_at = None;
        self.task = None;
    }

    /// Forget the previous account's reading and drop its request.
    fn restart(&mut self) {
        self.cancel();
        self.tier = None;
        self.asked = 0;
        self.account = None;
    }

    fn reading(&self) -> crate::billing::PlanReading {
        crate::billing::PlanReading {
            tier: self.tier,
            asked: self.asked,
        }
    }

    /// Hold `answer` if it is newer than the reading held, for `account`.
    fn take(&mut self, answer: crate::billing::PlanReading, account: Option<String>) {
        if answer.replaces(self.reading()) {
            self.tier = answer.tier;
            self.asked = answer.asked;
            self.account = account;
        }
    }
}

/// One cache and one initial connection attempt per paired endpoint. Once
/// attached, the existing IPC/Iroh supervisor owns reconnects and snapshots.
struct RemoteComputer {
    name: String,
    grant: [u8; 16],
    chat: Option<Entity<ChatScreen>>,
    attempt: ConnectionAttempt,
}

#[derive(Clone)]
struct PendingNavigation {
    request: Navigate,
    source: Option<(gpui::EntityId, u64)>,
}

/// A rename belongs to the owner and pairing that admitted it, regardless of
/// which computer the user is viewing when its response arrives.
struct PendingProjectRename {
    target: ProjectTarget,
    account: String,
    owner: gpui::EntityId,
    grant: Option<[u8; 16]>,
    source: gpui::WeakEntity<ChatScreen>,
}

struct PendingTaskAction {
    request: TaskActionRequest,
    account: String,
    owner: gpui::EntityId,
    grant: Option<[u8; 16]>,
    source: gpui::WeakEntity<ChatScreen>,
}

enum ConnectionAttempt {
    Idle,
    Connecting {
        id: u64,
        /// Automatic retries keep the last failure visible instead of flashing a spinner.
        previous_error: Option<String>,
    },
    Failed {
        message: String,
        retry_at: std::time::Instant,
    },
}
impl RemoteComputer {
    fn should_connect(&self, now: std::time::Instant) -> bool {
        self.chat.is_none()
            && match &self.attempt {
                ConnectionAttempt::Idle => true,
                ConnectionAttempt::Connecting { .. } => false,
                ConnectionAttempt::Failed { message, retry_at } => {
                    !crate::remote::wire::is_protocol_incompatibility_refusal(message)
                        && now >= *retry_at
                }
            }
    }

    fn begin_connect(&mut self, id: u64, background: bool) {
        let previous_error = if background {
            match &self.attempt {
                ConnectionAttempt::Failed { message, .. } => Some(message.clone()),
                _ => None,
            }
        } else {
            None
        };
        self.attempt = ConnectionAttempt::Connecting { id, previous_error };
    }

    /// An explicit click reveals an automatic check already in flight.
    fn reveal_connection(&mut self) -> bool {
        match &mut self.attempt {
            ConnectionAttempt::Connecting { previous_error, .. } => previous_error.take().is_some(),
            _ => false,
        }
    }

    fn pending(&self, key: String) -> Computer {
        Computer::pending(key, self.name.clone(), self.error())
    }

    fn error(&self) -> Option<String> {
        match &self.attempt {
            ConnectionAttempt::Connecting {
                previous_error: Some(message),
                ..
            }
            | ConnectionAttempt::Failed { message, .. } => Some(
                if crate::remote::wire::is_protocol_incompatibility_refusal(message) {
                    tr("native-remote-update-required").to_string()
                } else {
                    message.clone()
                },
            ),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StoreAttentionKind {
    Operation,
    Persistence,
}

struct StoreAttention {
    kind: StoreAttentionKind,
    message: UiText,
    retry: bool,
    store_id: Option<String>,
    epoch: u64,
}

struct MapleApp {
    backend: Arc<AgentBackend>,
    screen: Screen,
    user_id: Option<String>,
    /// The chat screen is parked while settings is open so Back returns to
    /// it with its state intact.
    parked_chat: Option<Entity<ChatScreen>>,
    local_chat: Option<Entity<ChatScreen>>,
    selected_host: Option<String>,
    remote_computers: std::collections::BTreeMap<String, RemoteComputer>,
    /// An empty startup projection is provisional until this account's first
    /// paired-computer status arrives. It must not replace saved grouping.
    remote_inventory_loaded: bool,
    next_connection_attempt: u64,
    requested_navigation: Option<PendingNavigation>,
    computers_sync_pending: bool,
    remote_enabled: Arc<std::sync::atomic::AtomicBool>,
    store_resident: Arc<std::sync::atomic::AtomicBool>,
    store_load_epoch: u64,
    /// Counts `StoreStateChanged` events handled, so a slower store_status
    /// reply cannot overrule a state the host reported after it.
    store_state_event: u64,
    store_ready: bool,
    store_id: Option<String>,
    store_notice: Option<UiText>,
    store_notice_is_error: bool,
    seen_store_notice_operation: Option<String>,
    inline_password_completion: Option<String>,
    mode_change_notice: Option<ModeChangeNotice>,
    inline_mode_notice: Option<ModeChangeNotice>,
    password_settings_refresh_pending: bool,
    password_settings_refreshing: bool,
    persistence_status: maple_agent::store::PersistenceStatus,
    persistence_retrying: bool,
    #[cfg(feature = "proxy")]
    local_api_revision: u64,
    #[cfg(feature = "proxy")]
    local_api_host_epoch: u64,
    #[cfg(feature = "proxy")]
    local_api_refreshing: bool,
    #[cfg(feature = "proxy")]
    local_api_refresh_again: bool,
    pending_store_attention: std::collections::VecDeque<StoreAttention>,
    store_attention_open: bool,
    restore_window_geometry: bool,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    tray: Option<crate::tray::StatusIcon>,
    remote_bridges: std::cell::RefCell<Vec<gpui::Task<()>>>,
    /// One viewer-confirmed cross-computer deletion batch at a time.
    bulk_delete: Option<bulk_delete::ActiveBulkDelete>,
    next_bulk_delete_id: u64,
    settings: crate::settings::AppSettings,
    updater: crate::update::Controller,
    restart_prompt_pending: bool,
    /// The complete live shortcut map. Settings mutations prepare a full
    /// replacement before this runtime clears GPUI's process-wide bindings.
    shortcuts: crate::shortcuts::ShortcutRuntime,
    /// Created once; re-creating it per render leaked an entity per frame.
    titlebar: Entity<TitleBar>,
    plan_check: PlanCheck,
    native_locale: Option<unic_langid::LanguageIdentifier>,
    native_messages: ui::i18n::MessageCache,
}

impl MapleApp {
    fn apply_store_completion_notice(
        &mut self,
        status: &DesktopStoreStatus,
        cx: &mut Context<Self>,
    ) {
        if self.store_id.is_some() && status.store_id.is_some() && self.store_id != status.store_id
        {
            // A local form can be queued while another client replaces the
            // store. Never reattach its old pending edits to that generation.
            crate::settings::discard_decrypted_cache();
            self.inline_mode_notice = None;
            self.inline_password_completion = None;
            self.store_id = status.store_id.clone();
            self.screen = Screen::Restoring;
            // The replaced store's theme and its account's plan go with it,
            // Maintenance included.
            self.plan_check.restart();
            self.clear_store_ui(Some(standard_look()), cx);
            if status.state == maple_agent::store::StoreState::Open {
                self.load_open_store(cx);
            } else {
                self.show_store_state(status.state.clone(), cx);
            }
            return;
        }
        if self.store_id.is_none() {
            self.store_id = status.store_id.clone();
        }
        self.apply_persistence_status(status.persistence_status.clone(), cx);
        let pending_operation = match &self.screen {
            Screen::Settings(settings) => settings
                .read(cx)
                .pending_password_operation_id(cx)
                .map(str::to_owned),
            _ => None,
        };
        let inline_recipient =
            status.matches_pending_password_operation(pending_operation.as_deref());
        let notice = status
            .current_mode_notice()
            .filter(|notice| self.inline_mode_notice.as_ref() != Some(*notice))
            .cloned();
        let defer_mode_notice = inline_recipient
            && notice.as_ref().is_some_and(|notice| {
                status
                    .completion_notice
                    .as_ref()
                    .and_then(|completion| completion.mode_notice_id.as_deref())
                    == Some(notice.notice_id.as_str())
            });
        if !defer_mode_notice && self.mode_change_notice != notice {
            self.mode_change_notice = notice;
            cx.notify();
        }
        if status.reconcile_password_completion_notice(
            &mut self.seen_store_notice_operation,
            &mut self.store_notice,
            &mut self.store_notice_is_error,
            inline_recipient,
            self.inline_password_completion.as_deref(),
        ) {
            if let Some(message) = self.store_notice.clone() {
                self.present_store_attention(message, StoreAttentionKind::Operation, false, cx);
            }
            cx.notify();
        }
    }

    /// Operational feedback belongs to its form. If that recipient is gone,
    /// use a proper window dialog for an attention-worthy result; never insert
    /// operation messages into the application's page chrome.
    fn present_store_attention(
        &mut self,
        message: UiText,
        kind: StoreAttentionKind,
        retry: bool,
        cx: &mut Context<Self>,
    ) {
        match &self.screen {
            Screen::StoreGate(gate)
                if self.backend.store_state() != maple_agent::store::StoreState::Open =>
            {
                gate.update(cx, |gate, cx| gate.show_local_store_notice(message, cx));
                return;
            }
            Screen::Settings(settings)
                if settings.update(cx, |settings, cx| {
                    settings.show_local_store_notice(message.clone(), cx)
                }) =>
            {
                return;
            }
            _ => {}
        }
        // Preserve the latest result from each independent latch. Deduplication
        // by the two kinds bounds this queue without one source hiding another.
        let attention = StoreAttention {
            kind,
            message,
            retry,
            store_id: self.store_id.clone(),
            epoch: self.store_load_epoch,
        };
        if let Some(pending) = self
            .pending_store_attention
            .iter_mut()
            .find(|pending| pending.kind == kind)
        {
            *pending = attention;
        } else {
            self.pending_store_attention.push_back(attention);
        }
        cx.notify();
    }

    fn present_pending_store_attention(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.store_attention_open {
            return;
        }
        let attention = loop {
            let Some(attention) = self.pending_store_attention.pop_front() else {
                return;
            };
            if self.attention_matches_current_store(&attention) {
                break attention;
            }
        };
        let title = tr(if attention.retry {
            "native-save-failed"
        } else {
            "native-store-attention"
        });
        let buttons = if attention.retry {
            vec![
                NativeDialogButton::calm(
                    "native-attention-keep-viewing",
                    tr("native-keep-viewing"),
                ),
                NativeDialogButton::accent(
                    "native-attention-retry-saving",
                    tr("native-retry-saving"),
                ),
            ]
        } else {
            vec![NativeDialogButton::accent(
                "native-attention-ok",
                tr("native-ok"),
            )]
        };
        let prompt = show_native_dialog(title, attention.message.resolve(), buttons, 300., cx);
        self.store_attention_open = true;
        cx.spawn(async move |this, cx| {
            let response = prompt.await;
            let _ = this.update(cx, |this, cx| {
                this.store_attention_open = false;
                if this.attention_matches_current_store(&attention) {
                    if response.is_err()
                        && !this
                            .pending_store_attention
                            .iter()
                            .any(|pending| pending.kind == attention.kind)
                    {
                        // Closing the dialog before delivery does not consume
                        // the warning. A later foreground render can retry it.
                        // No notify here: it would also retry every frame when
                        // opening the dialog window failed.
                        this.pending_store_attention.push_front(attention);
                        return;
                    }
                    if response == Ok(1) && attention.retry {
                        this.retry_persistence(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn attention_matches_current_store(&self, attention: &StoreAttention) -> bool {
        if attention.store_id.is_some() {
            attention.store_id == self.store_id
        } else {
            self.store_id.is_none() && attention.epoch == self.store_load_epoch
        }
    }

    fn password_settings_finished(
        &mut self,
        event: &ui::store_gate::PasswordFormFinished,
        cx: &mut Context<Self>,
    ) {
        if event.cancelled {
            return;
        }
        if event.notice.is_none() {
            if let Some(operation) = &event.completion_operation_id {
                self.inline_password_completion = Some(operation.clone());
                if self.seen_store_notice_operation.as_ref() == Some(operation)
                    && !self.store_notice_is_error
                {
                    self.store_notice = None;
                }
            }
            if event.completion_operation_id.is_some()
                && let Some(notice) = &event.mode_notice
                && self.store_id.as_deref() == Some(notice.store_id.as_str())
            {
                self.acknowledge_inline_mode_notice(notice.clone(), cx);
            }
        }
        self.refresh_password_settings(cx);
        cx.notify();
    }

    fn acknowledge_inline_mode_notice(&mut self, notice: ModeChangeNotice, cx: &mut Context<Self>) {
        self.inline_mode_notice = Some(notice.clone());
        if self.mode_change_notice.as_ref() == Some(&notice) {
            self.mode_change_notice = None;
        }
        let backend = self.backend.clone();
        let requested = notice.clone();
        let acknowledgement = backend.clone().spawn(async move {
            backend
                .local_control::<bool>(
                    "acknowledge_mode_change_notice",
                    (&requested.store_id, &requested.notice_id),
                )
                .await
        });
        cx.spawn(async move |this, cx| {
            let result = acknowledgement.await;
            let _ = this.update(cx, |this, cx| {
                this.finish_inline_mode_notice_ack(notice, matches!(result, Ok(Ok(true))), cx);
            });
        })
        .detach();
    }

    fn finish_inline_mode_notice_ack(
        &mut self,
        notice: ModeChangeNotice,
        acknowledged: bool,
        cx: &mut Context<Self>,
    ) {
        if acknowledged && let Screen::Settings(settings) = &self.screen {
            settings.update(cx, |settings, cx| {
                settings.record_mode_notice_ack(&notice, cx)
            });
        }
        if !acknowledged && self.inline_mode_notice.as_ref() == Some(&notice) {
            self.inline_mode_notice = None;
            if self.store_id.as_deref() == Some(notice.store_id.as_str())
                && self.backend.store_state() == maple_agent::store::StoreState::Open
                && self
                    .mode_change_notice
                    .as_ref()
                    .is_none_or(|current| current == &notice)
            {
                self.mode_change_notice = Some(notice);
            }
        }
        // A failed stale acknowledgement never replaces a newer known notice.
        cx.notify();
    }

    fn refresh_password_settings(&mut self, cx: &mut Context<Self>) {
        self.password_settings_refresh_pending = true;
        if self.password_settings_refreshing
            || self.backend.store_state() != maple_agent::store::StoreState::Open
        {
            return;
        }
        self.password_settings_refresh_pending = false;
        self.password_settings_refreshing = true;
        let epoch = self.store_load_epoch;
        let previous_store = self.store_id.clone();
        let previous_account = self.user_id.clone();
        let backend = self.backend.clone();
        let load = backend.clone().spawn(async move {
            let (settings, status) = tokio::join!(
                backend.get_ui_settings(),
                backend.local_control::<DesktopStoreStatus>("store_status", ())
            );
            settings.and_then(|settings| status.map(|status| (settings, status)))
        });
        cx.spawn(async move |this, cx| {
            let result = load.await;
            let _ = this.update(cx, |this, cx| {
                this.password_settings_refreshing = false;
                if this.store_load_epoch != epoch || this.user_id != previous_account {
                    return;
                }
                if let Ok(Ok((mut settings, status))) = result {
                    if this.backend.store_state() != maple_agent::store::StoreState::Open
                        || status.state != maple_agent::store::StoreState::Open
                    {
                        this.password_settings_refresh_pending = true;
                        return;
                    }
                    if previous_store.is_some() && previous_store != status.store_id {
                        this.apply_store_completion_notice(&status, cx);
                        return;
                    }
                    this.store_id = status.store_id.clone();
                    settings.store_password_mode = status.mode != "plain";
                    crate::settings::attach_backend(this.backend.clone(), settings);
                    this.apply_refreshed_password_settings(crate::settings::load_settings(), cx);
                    this.apply_store_completion_notice(&status, cx);
                    this.set_store_resident(status.keeps_resident(), cx);
                    if let Screen::Settings(settings) = &this.screen {
                        settings.update(cx, |settings, cx| settings.refresh_encryption_status(cx));
                    }
                    if let Some(chat) = &this.local_chat {
                        chat.update(cx, |chat, cx| chat.end_store_maintenance(cx));
                    }
                    this.load_dictionary(epoch, cx);
                    cx.notify();
                } else {
                    // Open may have reached the event stream after the reply,
                    // or a connection may have changed during this refresh.
                    this.password_settings_refresh_pending = true;
                }
            });
        })
        .detach();
    }

    fn apply_refreshed_password_settings(
        &mut self,
        settings: crate::settings::AppSettings,
        cx: &mut Context<Self>,
    ) {
        // Account presentation state has a separate owner API. A global
        // settings refresh must not discard its hydrated nicknames.
        let remote_sidebars = std::mem::take(&mut self.settings.remote_sidebars);
        self.settings = settings;
        self.settings.remote_sidebars = remote_sidebars;
        if let Screen::Settings(screen) = &self.screen {
            screen.update(cx, |screen, cx| {
                screen.refresh_store_password_mode(self.settings.store_password_mode, cx)
            });
        }
        // Parked and remote views can still emit notifications while Settings
        // is open. Apply the authoritative mode before either resumes work.
        for chat in self.local_chat.iter().chain(
            self.remote_computers
                .values()
                .filter_map(|computer| computer.chat.as_ref()),
        ) {
            chat.update(cx, |chat, _| {
                chat.apply_notification_settings(&self.settings)
            });
        }
    }

    fn verify_current_store_state(&mut self, cx: &mut Context<Self>) {
        crate::settings::clear_decrypted_cache();
        ui::spell::clear_user_words();
        // Verification may resume the same open store without rehydrating its
        // locale. Clear it only when retiring the store or changing identity.
        self.password_settings_refresh_pending = true;
        let epoch = self.store_load_epoch;
        let backend = self.backend.clone();
        let state_event = self.store_state_event;
        let query = backend.clone().spawn(async move {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                backend.local_control::<DesktopStoreStatus>("store_status", ()),
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            let result = query.await;
            let _ = this.update(cx, |this, cx| {
                if this.store_load_epoch != epoch {
                    return;
                }
                // A state event that arrived after this query was sent is
                // newer, and its own handling already ran. This reply may
                // predate it: a Maintenance answer landing after Open would
                // pause the chat again with nothing left to resume it.
                if this.store_state_event != state_event {
                    return;
                }
                if let Ok(Ok(Ok(status))) = result {
                    this.apply_store_completion_notice(&status, cx);
                    if this.store_load_epoch == epoch {
                        this.show_store_state(status.state, cx);
                    }
                } else {
                    this.show_store_state(maple_agent::store::StoreState::Maintenance, cx);
                }
            });
        })
        .detach();
    }

    fn apply_persistence_status(
        &mut self,
        status: maple_agent::store::PersistenceStatus,
        cx: &mut Context<Self>,
    ) {
        if self.store_id.is_some()
            && status.store_id != self.store_id
            && (status.store_id.is_some()
                || self.backend.store_state() == maple_agent::store::StoreState::Open)
        {
            return;
        }
        if self.persistence_status.store_id == status.store_id
            && self.persistence_status.revision > status.revision
        {
            return;
        }
        if self.persistence_status != status {
            let new_failure = status
                .failure
                .as_ref()
                .filter(|failure| {
                    self.persistence_status
                        .failure
                        .as_ref()
                        .is_none_or(|previous| {
                            previous.store_id != failure.store_id
                                || previous.reason != failure.reason
                        })
                })
                .cloned();
            self.persistence_status = status;
            if let Screen::Settings(settings) = &self.screen {
                settings.update(cx, |settings, cx| settings.refresh_encryption_status(cx));
            }
            if let Some(failure) = new_failure {
                let open = self.backend.store_state() == maple_agent::store::StoreState::Open;
                self.present_store_attention(
                    persistence_feedback_message(&failure, open),
                    StoreAttentionKind::Persistence,
                    open,
                    cx,
                );
            }
            cx.notify();
        }
    }

    fn retry_persistence(&mut self, cx: &mut Context<Self>) {
        if self.persistence_retrying
            || self.backend.store_state() != maple_agent::store::StoreState::Open
        {
            return;
        }
        self.persistence_retrying = true;
        let backend = self.backend.clone();
        let retry = backend.clone().spawn(async move {
            crate::settings::flush_pending().await?;
            backend
                .local_control::<()>("retry_store_persistence", ())
                .await?;
            backend
                .local_control::<DesktopStoreStatus>("store_status", ())
                .await
        });
        cx.spawn(async move |this, cx| {
            let result = retry.await;
            let _ = this.update(cx, |this, cx| {
                this.persistence_retrying = false;
                if let Ok(Ok(status)) = result {
                    this.apply_store_completion_notice(&status, cx);
                }
                // An error leaves the contextual save-failure latch visible.
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Forward a batch of backend service events to the chat screen when
    /// one exists, parked behind Settings included, so a run that ends
    /// meanwhile shows ended on return. One batch is one render, however
    /// many events arrived.
    fn handle_service_events(
        &mut self,
        events: Vec<maple_agent::agent::AgentServiceEvent>,
        cx: &mut Context<Self>,
    ) {
        let mut batch = Vec::new();
        for event in events {
            #[cfg(feature = "proxy")]
            if matches!(
                event,
                maple_agent::agent::AgentServiceEvent::LocalApiChanged
            ) {
                self.refresh_local_api(cx);
                continue;
            }
            if let maple_agent::agent::AgentServiceEvent::PersistenceFailureChanged { status } =
                &event
            {
                self.apply_persistence_status(status.clone(), cx);
                // The local (possibly parked) chat owns the persistent Retry
                // control beside its composer as well as the desktop alert.
                batch.push(event);
            } else if matches!(
                &event,
                maple_agent::agent::AgentServiceEvent::HostReconnected
            ) {
                // A restarted host has a new in-memory revision baseline.
                self.persistence_status.revision = 0;
                #[cfg(feature = "proxy")]
                {
                    self.local_api_revision = 0;
                    self.local_api_host_epoch = self.local_api_host_epoch.wrapping_add(1);
                    self.local_api_refreshing = false;
                    self.local_api_refresh_again = false;
                    if let Screen::Settings(settings) = &self.screen {
                        settings.update(cx, |settings, cx| settings.local_api_host_reconnected(cx));
                    }
                    self.refresh_local_api(cx);
                }
                self.verify_current_store_state(cx);
                batch.push(event);
            } else if let maple_agent::agent::AgentServiceEvent::StoreStateChanged { state } =
                &event
            {
                self.forward_service_events(std::mem::take(&mut batch), cx);
                self.store_state_event = self.store_state_event.wrapping_add(1);
                if *state == maple_agent::store::StoreState::Maintenance {
                    self.pause_local_chat_for_store_maintenance(cx);
                }
                if *state == maple_agent::store::StoreState::Maintenance
                    && matches!(&self.screen, Screen::Settings(_))
                {
                    self.verify_current_store_state(cx);
                } else {
                    self.show_store_state(state.clone(), cx);
                }
            } else if let maple_agent::agent::AgentServiceEvent::AccountChanged(user_id) = &event {
                // Deliver the old account's queued frames only to its screen.
                // A reconnect may discover a sign-out/account change while away.
                self.forward_service_events(std::mem::take(&mut batch), cx);
                if self.store_ready
                    && self.backend.store_state() == maple_agent::store::StoreState::Open
                    && &self.user_id != user_id
                {
                    match user_id {
                        Some(user_id) => self.open_chat(user_id.clone(), cx),
                        None => self.show_login(cx),
                    }
                }
            } else {
                batch.push(event);
            }
        }
        self.forward_service_events(batch, cx);
    }

    /// Clears the open store's UI and settings. `look` replaces the theme on
    /// screen; `None` keeps it.
    fn clear_store_ui(&mut self, look: Option<ui::theme::Preference>, cx: &mut Context<Self>) {
        self.store_load_epoch = self.store_load_epoch.wrapping_add(1);
        self.password_settings_refresh_pending = false;
        self.store_ready = false;
        self.updater.set_auto_download(false);
        crate::settings::clear_decrypted_cache();
        ui::spell::clear_user_words();
        ui::i18n::clear_saved_preference();
        self.settings = crate::settings::AppSettings::default();
        if let Some(look) = look {
            ui::theme::apply_preference(look, cx);
        }
        ui::typography::apply(
            ui::typography::ChatFontFamily::parse(&self.settings.chat_font_family),
            self.settings.chat_font_size,
        );
        cx.set_reduce_motion(self.settings.reduce_motion);
        if let Err(error) = self
            .shortcuts
            .replace(&self.settings.shortcut_overrides, cx)
        {
            log::warn!("Could not reset locked-store shortcuts: {error}");
        }
        self.parked_chat = None;
        self.local_chat = None;
        self.remote_computers.clear();
        self.remote_inventory_loaded = false;
        self.requested_navigation = None;
        self.selected_host = None;
        self.user_id = None;
    }

    fn pause_local_chat_for_store_maintenance(&mut self, cx: &mut Context<Self>) {
        if let Some(chat) = &self.local_chat {
            chat.update(cx, |chat, cx| chat.begin_store_maintenance(cx));
        }
    }

    fn show_store_state(&mut self, state: maple_agent::store::StoreState, cx: &mut Context<Self>) {
        if state == maple_agent::store::StoreState::Open {
            if !self.store_ready {
                self.load_open_store(cx);
            } else if self.password_settings_refresh_pending {
                self.refresh_password_settings(cx);
            }
            return;
        }
        if state == maple_agent::store::StoreState::Maintenance
            && matches!(&self.screen, Screen::Settings(settings) if settings.read(cx).password_operation_busy(cx))
        {
            self.pause_local_chat_for_store_maintenance(cx);
            // This form owns the operation and already shows its progress.
            // Encryption export preserves the generation and account data;
            // locked/damaged/erased states still take the normal clearing path.
            self.set_store_resident(true, cx);
            self.password_settings_refresh_pending = true;
            return;
        }
        // Maintenance is brief and keeps the theme on screen, including the
        // one worn at startup; a locked or damaged store wears the standard one.
        // Open Settings' newer plan reading comes back first, and the saved
        // look as the plan allows it replaces any preview.
        let maintenance = state == maple_agent::store::StoreState::Maintenance;
        self.adopt_settings_plan(cx);
        let look = if maintenance {
            self.store_ready.then(|| self.saved_look(cx))
        } else {
            Some(standard_look())
        };
        self.clear_store_ui(look, cx);
        self.set_store_resident(maintenance, cx);
        let gate = cx.new(|cx| ui::store_gate::StoreGate::new(self.backend.clone(), state, cx));
        cx.subscribe(
            &gate,
            |app, _, _event: &ui::store_gate::StoreGateChanged, cx| {
                let backend = app.backend.clone();
                let query = backend.clone().spawn(async move {
                    backend
                        .local_control::<DesktopStoreStatus>("store_status", ())
                        .await
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(status)) = query.await {
                        let _ = this.update(cx, |this, cx| {
                            this.apply_store_completion_notice(&status, cx);
                            this.show_store_state(status.state, cx);
                        });
                    }
                })
                .detach();
            },
        )
        .detach();
        self.screen = Screen::StoreGate(gate);
        cx.notify();
    }

    /// Settings bootstrap is a bounded host request. Dictionary pages load
    /// separately; no full account/project/task snapshot blocks first paint.
    fn load_open_store(&mut self, cx: &mut Context<Self>) {
        self.store_load_epoch = self.store_load_epoch.wrapping_add(1);
        let epoch = self.store_load_epoch;
        self.screen = Screen::Restoring;
        let backend = self.backend.clone();
        let load = backend.clone().spawn(async move {
            let (settings, status) = tokio::join!(
                backend.get_ui_settings(),
                backend.local_control::<DesktopStoreStatus>("store_status", ()),
            );
            settings.and_then(|settings| status.map(|status| (settings, status)))
        });
        cx.spawn(async move |this, cx| match load.await {
            Ok(Ok((settings, status))) => {
                let _ = this.update(cx, |this, cx| {
                    if this.store_load_epoch != epoch
                        || status.state != maple_agent::store::StoreState::Open
                        || this.backend.store_state() != maple_agent::store::StoreState::Open
                    {
                        return;
                    }
                    this.adopt_store_id(status.store_id.clone());
                    this.apply_store_completion_notice(&status, cx);
                    crate::settings::attach_backend(this.backend.clone(), settings);
                    this.settings = crate::settings::load_settings();
                    this.store_ready = true;
                    let updater = this.updater.clone();
                    let automatic = this.settings.automatic_update_downloads;
                    updater.set_auto_download(automatic);
                    // Retain the previous app until current Open-store bootstrap
                    // succeeds; never use provisional download preferences.
                    drop(this.backend.spawn(async move {
                        updater.run().await;
                    }));
                    if std::mem::replace(&mut this.restore_window_geometry, false)
                        && let Some(saved) = this
                            .settings
                            .window
                            .clone()
                            .map(crate::settings::WindowState::clamped)
                    {
                        let root_id = cx.entity().entity_id();
                        for handle in cx.windows() {
                            let _ = handle.update(cx, |_, window, cx| {
                                if window
                                    .root::<MapleApp>()
                                    .flatten()
                                    .is_some_and(|root| root.entity_id() == root_id)
                                {
                                    #[cfg(target_os = "macos")]
                                    let placed = native_window::place(window, cx, &saved);
                                    #[cfg(not(target_os = "macos"))]
                                    let placed = {
                                        let _ = cx;
                                        false
                                    };
                                    if !placed {
                                        window.resize(size(px(saved.width), px(saved.height)));
                                    }
                                    if saved.maximized && !window.is_maximized() {
                                        window.zoom_window();
                                    }
                                }
                            });
                        }
                    }
                    this.set_store_resident(status.keeps_resident(), cx);
                    ui::i18n::initialize_saved_preference(this.settings.locale.as_deref());
                    this.keep_plan_for(this.backend.saved_user_id());
                    ui::theme::apply_preference(this.wearable_theme(), cx);
                    ui::typography::apply(
                        ui::typography::ChatFontFamily::parse(&this.settings.chat_font_family),
                        this.settings.chat_font_size,
                    );
                    cx.set_reduce_motion(this.settings.reduce_motion);
                    if let Err(error) = this
                        .shortcuts
                        .replace(&this.settings.shortcut_overrides, cx)
                    {
                        log::warn!("Could not load stored shortcuts: {error}");
                    }
                    match this.backend.saved_user_id() {
                        Some(user) => {
                            this.open_chat(user, cx);
                            let restore = this.backend.restore_in_background();
                            cx.spawn(async move |this, cx| {
                                if restore.await.ok()
                                    == Some(crate::backend::RestoreOutcome::Rejected)
                                {
                                    let _ = this.update(cx, |this, cx| {
                                        if this.store_load_epoch == epoch {
                                            this.show_login(cx);
                                        }
                                    });
                                }
                            })
                            .detach();
                        }
                        None => this.show_login(cx),
                    }
                    this.load_dictionary(epoch, cx);
                });
            }
            result => {
                log::warn!("Could not load Maple preferences: {result:?}");
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.store_load_epoch == epoch
                        && this.backend.store_state() == maple_agent::store::StoreState::Open
                    {
                        this.load_open_store(cx);
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn load_dictionary(&self, epoch: u64, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let load = backend.clone().spawn(async move {
            let mut words = Vec::new();
            let mut after = None;
            loop {
                let page = backend.dictionary(after, 200).await?;
                words.extend(page.words);
                match page.next {
                    Some(next) => after = Some(next),
                    None => return Ok::<_, String>(words),
                }
            }
        });
        cx.spawn(async move |this, cx| match load.await {
            Ok(Ok(words)) => {
                let _ = this.update(cx, |this, _| {
                    if this.store_load_epoch == epoch && this.store_ready {
                        ui::spell::install_user_words(words);
                    }
                });
            }
            result => log::warn!("Could not load Maple dictionary: {result:?}"),
        })
        .detach();
    }

    fn set_store_resident(&mut self, resident: bool, cx: &mut Context<Self>) {
        self.store_resident
            .store(resident, std::sync::atomic::Ordering::Release);
        self.update_tray();
        cx.notify();
    }

    #[cfg(feature = "proxy")]
    fn refresh_local_api(&mut self, cx: &mut Context<Self>) {
        if self.local_api_refreshing {
            self.local_api_refresh_again = true;
            return;
        }
        self.local_api_refreshing = true;
        let backend = self.backend.clone();
        let epoch = self.store_load_epoch;
        let host_epoch = self.local_api_host_epoch;
        let bridge = ui::task::call(
            &self.backend,
            async move {
                let status = backend.get_local_api_status().await?;
                let store = backend
                    .local_control::<DesktopStoreStatus>("store_status", ())
                    .await?;
                Ok((status, store))
            },
            cx,
            move |app, result, cx| {
                if app.local_api_host_epoch != host_epoch {
                    return;
                }
                app.local_api_refreshing = false;
                if app.store_load_epoch == epoch
                    && let Ok((status, store)) = result
                    && status.revision >= app.local_api_revision
                {
                    app.local_api_revision = status.revision;
                    app.set_store_resident(store.keeps_resident(), cx);
                    if let Screen::Settings(settings) = &app.screen {
                        settings
                            .update(cx, |settings, cx| settings.set_local_api_status(status, cx));
                    }
                }
                if std::mem::take(&mut app.local_api_refresh_again) {
                    app.refresh_local_api(cx);
                }
            },
        );
        ui::task::retain(&self.remote_bridges, bridge);
    }

    fn update_tray(&self) {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        if let Some(tray) = &self.tray {
            tray.set_state(
                self.remote_enabled
                    .load(std::sync::atomic::Ordering::Acquire),
                self.store_resident
                    .load(std::sync::atomic::Ordering::Acquire),
            );
        }
    }

    fn forward_service_events(
        &mut self,
        events: Vec<maple_agent::agent::AgentServiceEvent>,
        cx: &mut Context<Self>,
    ) {
        if let Some(chat) = &self.local_chat {
            chat.update(cx, |chat, cx| chat.handle_service_events(events, cx));
        }
    }

    fn set_update(&mut self, snapshot: crate::update::Snapshot, cx: &mut Context<Self>) {
        if self.updater.restart_path().is_some() {
            // No old chat/settings controls remain actionable after the host
            // stop and replacement. Backend admission is retired independently.
            cx.notify();
            return;
        }
        if let Some(chat) = &self.local_chat {
            chat.update(cx, |chat, cx| chat.set_update(snapshot.clone(), cx));
        }
        if let Screen::Settings(settings) = &self.screen {
            settings.update(cx, |settings, cx| settings.set_update(snapshot, cx));
        }
    }

    fn show_about(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        match &self.screen {
            Screen::Settings(settings) => {
                settings.update(cx, |settings, cx| settings.show_about(cx))
            }
            Screen::Chat(_) => self.show_settings(Section::About, cx),
            _ => {
                let details = tr_args(
                    "native-about-details",
                    [
                        ("version", TitleBar::version().into()),
                        (
                            "status",
                            ui::settings::presentation::update_label(
                                &self.updater.snapshot(),
                                &self.native_messages,
                            )
                            .into(),
                        ),
                    ],
                );
                let prompt = show_native_dialog_with_default(
                    crate::profile::DISPLAY_NAME.into(),
                    details,
                    vec![
                        NativeDialogButton::calm(
                            "native-about-show-log",
                            tr("native-startup-show-log"),
                        ),
                        NativeDialogButton::accent("native-about-ok", tr("native-ok")),
                    ],
                    1,
                    300.,
                    cx,
                );
                cx.spawn(async move |_, cx| {
                    if prompt.await == Ok(0) {
                        cx.update(show_diagnostic_log);
                    }
                })
                .detach();
            }
        }
    }

    fn update_action(&mut self, action: crate::update::UpdateAction, cx: &mut Context<Self>) {
        use crate::update::UpdateAction;
        if self.updater.restart_path().is_some() && action != UpdateAction::Relaunch {
            return;
        }
        if action == UpdateAction::ManualDownload {
            if let Some(url) = self.updater.snapshot().manual_download_url {
                cx.open_url(&url);
            }
            return;
        }
        if action == UpdateAction::Relaunch {
            if let Some(path) = self.updater.restart_path() {
                restart_installed_update(path, cx);
            }
            return;
        }
        if action == UpdateAction::Restart {
            if self.restart_prompt_pending
                || self.updater.snapshot().state != crate::update::State::Ready
                || cx
                    .try_global::<DesktopLifecycle>()
                    .is_some_and(|state| state.closing.get())
            {
                return;
            }
            self.restart_prompt_pending = true;
            let snapshot_version = self.updater.snapshot().version;
            let prompt_version = snapshot_version.as_deref().unwrap_or("unknown").to_owned();
            let title = snapshot_version.as_deref().map_or_else(
                || tr("update-confirmation-title"),
                |version| {
                    tr_args(
                        "update-confirmation-title-version",
                        [("version", version.into())],
                    )
                },
            );
            let answer = show_native_dialog(
                title,
                tr("update-confirmation-detail"),
                vec![
                    NativeDialogButton::calm(
                        "update-confirmation-later",
                        tr("update-confirmation-later"),
                    ),
                    NativeDialogButton::accent(
                        "update-confirmation-restart",
                        tr("update-confirmation-restart"),
                    ),
                ],
                300.,
                cx,
            );
            let controller = self.updater.clone();
            let backend = self.backend.clone();
            let install_backend = backend.clone();
            let bridge = cx.spawn(async move |this, cx| {
                let answer_result = answer.await;
                let accepted = answer_result == Ok(1);
                if !accepted {
                    let dismissal = match answer_result {
                        Ok(_) => "later",
                        Err(_) => "closed",
                    };
                    log::info!(
                        "update confirmation dismissed: version={prompt_version} reason={dismissal}"
                    );
                }
                let confirmed_version = match this.update(cx, |this, cx| {
                    if !accepted {
                        return None;
                    }
                    let snapshot = this.updater.snapshot();
                    let current_version = snapshot.version.as_deref().unwrap_or(&prompt_version);
                    if !this.store_ready {
                        log::warn!(
                            "update restart rejected after confirmation: version={current_version} reason=store-not-ready"
                        );
                        return None;
                    }
                    if this.backend.store_state() != maple_agent::store::StoreState::Open {
                        log::warn!(
                            "update restart rejected after confirmation: version={current_version} reason=store-not-open"
                        );
                        return None;
                    }
                    if snapshot.state != crate::update::State::Ready {
                        log::warn!(
                            "update restart rejected after confirmation: version={current_version} reason=update-not-ready"
                        );
                        return None;
                    }
                    if let Some(state) = cx.try_global::<DesktopLifecycle>()
                        && state.closing.replace(true)
                    {
                        log::warn!(
                            "update restart rejected after confirmation: version={current_version} reason=app-closing"
                        );
                        return None;
                    }
                    persist_window_state();
                    Some(current_version.to_owned())
                }) {
                    Ok(confirmed_version) => confirmed_version,
                    Err(_) => {
                        if accepted {
                            log::warn!(
                                "update restart rejected after confirmation: version={prompt_version} reason=app-dropped"
                            );
                        }
                        None
                    }
                };
                let confirmed = confirmed_version.is_some();
                let installed = if let Some(confirmed_version) = confirmed_version {
                    match backend
                        .spawn(async move { controller.install(install_backend).await })
                        .await
                    {
                        Ok(Ok(Some(path))) => {
                            log::info!(
                                "update install committed; handoff to restart: version={confirmed_version}"
                            );
                            Some(path)
                        }
                        Ok(Ok(None)) => {
                            log::warn!(
                                "update install ended without commit; cancelling quit: version={confirmed_version} outcome=no-commit"
                            );
                            None
                        }
                        Ok(Err(_)) => {
                            log::warn!(
                                "update install failed; cancelling quit: version={confirmed_version} outcome=error"
                            );
                            None
                        }
                        Err(_) => {
                            log::warn!(
                                "update install task failed to join; cancelling quit: version={confirmed_version} outcome=join-error"
                            );
                            None
                        }
                    }
                } else {
                    None
                };
                let _ = this.update(cx, |this, cx| {
                    this.restart_prompt_pending = false;
                    if let Some(path) = installed {
                        restart_installed_update(path, cx);
                    } else if confirmed {
                        cancel_quit(cx);
                    }
                });
            });
            ui::task::retain(&self.remote_bridges, bridge);
            return;
        }
        let controller = self.updater.clone();
        if let UpdateAction::AutomaticDownloads(enabled) = action {
            self.settings.automatic_update_downloads = enabled;
            controller.set_auto_download(enabled);
        }
        // Dropping a Tokio join handle deliberately detaches the operation.
        drop(self.backend.spawn(async move {
            match action {
                UpdateAction::Check => controller.check().await,
                UpdateAction::Download => controller.download().await,
                UpdateAction::Later => controller.later().await,
                UpdateAction::AutomaticDownloads(_) => controller.download_if_automatic().await,
                UpdateAction::Restart | UpdateAction::Relaunch | UpdateAction::ManualDownload => {}
            }
        }));
    }

    /// Tear down the chat screen and return to a fresh login form. A
    /// no-op when the login form is already showing, so a sign-out that
    /// is reported twice (Settings button, then the backend) keeps the
    /// form the user may already be typing in.
    fn show_login(&mut self, cx: &mut Context<Self>) {
        // Before the plan is forgotten, so the look Login keeps is the one
        // the account's plan allowed.
        self.retire_settings(cx);
        if let Some(user_id) = self.user_id.take() {
            crate::settings::retire_sidebar_account(&user_id);
        }
        self.settings.remote_sidebars.clear();
        self.set_remote_enabled(false, cx);
        self.parked_chat = None;
        self.local_chat = None;
        self.remote_computers.clear();
        self.remote_inventory_loaded = false;
        self.requested_navigation = None;
        self.selected_host = None;
        // The plan stays held for its account: signing back in to it wears
        // what it allows at once, and another account starts without it.
        self.plan_check.cancel();
        if matches!(self.screen, Screen::Login(_)) {
            return;
        }
        let backend = self.backend.clone();
        let login = cx.new(|cx| LoginScreen::new(backend, cx));
        self.subscribe_login(&login, cx);
        self.screen = Screen::Login(login);
        cx.notify();
    }

    /// Wire the login form: a successful sign-in opens the chat screen.
    fn subscribe_login(&mut self, login: &Entity<LoginScreen>, cx: &mut Context<Self>) {
        cx.subscribe(
            login,
            |app: &mut MapleApp, _emitter, event: &LoginSucceeded, cx| {
                app.open_chat(event.0.clone(), cx);
            },
        )
        .detach();
    }

    /// Show the chat screen for a signed-in account and wire its events.
    fn open_chat(&mut self, user_id: String, cx: &mut Context<Self>) {
        self.retire_settings(cx);
        if self.user_id.as_deref() != Some(user_id.as_str())
            && let Some(previous) = self.user_id.as_deref()
        {
            crate::settings::retire_sidebar_account(previous);
        }
        log::debug!(
            "startup: chat screen open at {} ms",
            crate::startup_elapsed()
        );
        self.settings.remote_sidebars.clear();
        let backend = self.backend.clone();
        let chat = cx.new(|cx| ChatScreen::new(backend, user_id.clone(), cx));
        chat.update(cx, |chat, cx| chat.set_update(self.updater.snapshot(), cx));
        self.user_id = Some(user_id);
        self.parked_chat = None;
        self.screen = Screen::Chat(chat.clone());
        self.local_chat = Some(chat.clone());
        self.remote_computers.clear();
        self.remote_inventory_loaded = false;
        self.requested_navigation = None;
        self.selected_host = None;
        self.subscribe_chat(&chat, cx);
        self.load_remote_sidebars(cx);
        // The same account keeps the plan it was read with (a store that
        // reopened, or signing back in); another starts without one and
        // wears its saved look until its own plan answers.
        if self.plan_check.account.is_some() && self.plan_check.account == self.user_id {
            self.plan_check.cancel();
        } else {
            self.plan_check.restart();
            self.wear_plan_theme(cx);
        }
        self.check_plan(false, cx);
        self.wear_debug_theme(cx);
        self.open_debug_settings(cx);
        cx.notify();
    }

    /// Wear the debug look ([`ui::settings::debug_look`]) once the chat is
    /// up, so a QA launch can capture any look without any input. Choosing
    /// a look in Settings, or any settings change, goes back to the saved
    /// one as usual.
    fn wear_debug_theme(&mut self, cx: &mut Context<Self>) {
        if let Some(look) = ui::settings::debug_look() {
            ui::theme::apply_preference(look, cx);
        }
    }

    /// Debug builds (never tests, never release) open Settings at the
    /// section MAPLE_DEBUG_OPEN_SETTINGS names (`appearance`, `themes` for
    /// Appearance with its Theme grid open, `usage`, `billing` or
    /// `general`) once the chat is up, so a QA launch can capture a
    /// Settings page without any input.
    fn open_debug_settings(&mut self, cx: &mut Context<Self>) {
        if !cfg!(debug_assertions) || cfg!(test) {
            return;
        }
        let Ok(name) = std::env::var("MAPLE_DEBUG_OPEN_SETTINGS") else {
            return;
        };
        let section = match name.trim() {
            "appearance" | "themes" => Section::Appearance,
            "usage" => Section::Usage,
            "billing" => Section::Billing,
            "general" => Section::General,
            _ => return,
        };
        self.show_settings(section, cx);
    }

    /// Read the signed-in account's plan from the billing service. The chat
    /// opens first and the gate replaces it only on a Free reading, so a
    /// slow or unreachable billing service never delays or blocks a paid
    /// plan. `explicit` is the gate's Check again, which answers in place.
    fn check_plan(&mut self, explicit: bool, cx: &mut Context<Self>) {
        let (Some(user_id), Some(owner)) = (
            self.user_id.clone(),
            self.local_chat.as_ref().map(Entity::entity_id),
        ) else {
            return;
        };
        if !matches!(
            self.screen,
            Screen::Chat(_) | Screen::Settings(_) | Screen::PlanGate(_)
        ) || (self.plan_check.pending && !explicit)
        {
            return;
        }
        if explicit && let Screen::PlanGate(gate) = &self.screen {
            gate.update(cx, |gate, cx| gate.set_checking(cx));
        }
        self.plan_check.seq += 1;
        self.plan_check.pending = true;
        let seq = self.plan_check.seq;
        let asked = crate::billing::PlanReading::ask();
        let backend = self.backend.clone();
        let account = user_id.clone();
        // Replacing an older request drops its bridge, so it never answers.
        self.plan_check.task = Some(ui::task::call(
            &self.backend,
            async move {
                let status = backend.billing_status(&account).await;
                if let Err(error) = &status {
                    log::warn!("plan check unavailable: {error}");
                }
                let access = crate::billing::PlanAccess::from_status(&status);
                let tier = status.as_ref().ok().and_then(|status| {
                    use crate::billing::BillingStatusExt as _;
                    status.known_tier()
                });
                // Only a gated guest needs its sign-in method: the dialog
                // shows the Account ID it signs in with on the website.
                let guest = access == crate::billing::PlanAccess::Blocked
                    && backend.account(&account).await.is_ok_and(|account| {
                        account.login_method == maple_agent::maple_api::MapleLoginMethod::Guest
                    });
                Ok((access, guest, tier))
            },
            cx,
            move |app, result, cx| {
                if app.plan_check.seq != seq
                    || app.user_id.as_deref() != Some(user_id.as_str())
                    || app.local_chat.as_ref().map(Entity::entity_id) != Some(owner)
                {
                    return;
                }
                app.plan_check.pending = false;
                app.plan_check.answered_at = Some(std::time::Instant::now());
                let (access, guest, tier) =
                    result.unwrap_or((crate::billing::PlanAccess::Unknown, false, None));
                app.take_plan_answer(crate::billing::PlanReading { tier, asked }, cx);
                app.apply_plan_reading(access, guest, explicit, cx);
            },
        ));
    }

    /// The saved look as the plan allows it: Auto in place of a Max theme
    /// the plan no longer includes, kept saved for when it does again.
    fn wearable_theme(&self) -> ui::theme::Preference {
        ui::settings::wearable(
            ui::theme::Preference::parse(&self.settings.theme),
            self.plan_check.tier,
        )
    }

    /// [`Self::wearable_theme`] with open Settings' newest choice and plan
    /// reading, which the app has not taken back yet. Never a preview.
    fn saved_look(&self, cx: &App) -> ui::theme::Preference {
        match &self.screen {
            Screen::Settings(settings) => settings.read(cx).shown_theme(),
            _ => self.wearable_theme(),
        }
    }

    /// Keep the plan held only if it was read for `user`, the account the
    /// store opens as: another account's plan (a replaced store, or one
    /// that opens signed in as someone else) would wear its theme for this
    /// one until its own check answers.
    fn keep_plan_for(&mut self, user: Option<String>) {
        if self.plan_check.account != user {
            self.plan_check.restart();
        }
    }

    /// Take the store the host opened as the one held. Another store than
    /// the one held replaced it while it was closed: the old one's cached
    /// data goes, and so does its account's plan, so the new store wears
    /// its saved look until its own plan answers. The same store reopening
    /// keeps the plan for the account it opens as ([`Self::keep_plan_for`]).
    fn adopt_store_id(&mut self, store_id: Option<String>) {
        if self.store_id.is_some() && self.store_id != store_id {
            crate::settings::discard_decrypted_cache();
            ui::spell::clear_user_words();
            ui::i18n::clear_saved_preference();
            self.plan_check.restart();
        }
        self.store_id = store_id;
    }

    /// An answer to the app's own plan check. A failed or unreadable one
    /// keeps the last tier (an outage or a plan this build cannot name never
    /// takes a theme away), and so does one whose request started before
    /// the reading held, here or in Settings. Open Settings gets the answer
    /// itself, not the app's tier, and settles it against its own.
    fn take_plan_answer(&mut self, answer: crate::billing::PlanReading, cx: &mut Context<Self>) {
        self.plan_check.take(answer, self.user_id.clone());
        if let Screen::Settings(settings) = &self.screen {
            settings.update(cx, |settings, cx| settings.take_plan_answer(answer, cx));
            return;
        }
        // An answer that names no plan changes nothing the plan allows.
        if answer.tier.is_some() {
            self.wear_plan_theme(cx);
        }
    }

    /// Wear Auto when the plan held takes the saved Max theme away, and the
    /// theme again when it gives it back, whatever is on screen; a debug
    /// look stays on. Until the store opens the saved look is unknown, so
    /// the plan waits for the store's own apply.
    fn wear_plan_theme(&mut self, cx: &mut Context<Self>) {
        let wear = self.wearable_theme();
        if self.store_ready
            && ui::settings::debug_look().is_none()
            && ui::theme::preference() != wear
        {
            ui::theme::transition_to(wear, cx);
        }
    }

    fn apply_plan_reading(
        &mut self,
        access: crate::billing::PlanAccess,
        guest: bool,
        explicit: bool,
        cx: &mut Context<Self>,
    ) {
        let gated = match &self.screen {
            Screen::PlanGate(_) => true,
            Screen::Chat(_) | Screen::Settings(_) => false,
            // Login, the store gate and the restoring placeholder have no
            // account to gate; the next chat opening checks again.
            _ => return,
        };
        match (gated, access.gated(gated)) {
            (false, true) => self.show_plan_gate(guest, cx),
            (true, false) => self.close_plan_gate(cx),
            (true, true) => {
                if let Screen::PlanGate(gate) = &self.screen {
                    let notice =
                        explicit.then_some(if access == crate::billing::PlanAccess::Blocked {
                            ui::plan_gate::STILL_FREE
                        } else {
                            ui::plan_gate::CHECK_FAILED
                        });
                    gate.update(cx, |gate, cx| gate.finish_check(notice, cx));
                }
            }
            (false, false) => {}
        }
    }

    fn show_plan_gate(&mut self, guest: bool, cx: &mut Context<Self>) {
        // Settings closes the way its Back does, keeping what it changed.
        if let Screen::Settings(settings) = &self.screen {
            let snapshot = settings.read(cx).settings_snapshot();
            self.close_settings(snapshot, cx);
        }
        if let Screen::Chat(chat) = &self.screen {
            chat.update(cx, |chat, cx| chat.set_visible(false, cx));
        }
        let account_id = guest.then(|| self.user_id.clone()).flatten();
        let gate = cx.new(|cx| ui::plan_gate::PlanGate::new(account_id, cx));
        cx.subscribe(
            &gate,
            |app: &mut MapleApp, emitter, event: &ui::plan_gate::PlanGateEvent, cx| {
                if !matches!(&app.screen, Screen::PlanGate(active) if active.entity_id() == emitter.entity_id())
                {
                    return;
                }
                match event {
                    ui::plan_gate::PlanGateEvent::CheckAgain => app.check_plan(true, cx),
                    // The hidden chat owns sign-out: it saves preferences,
                    // stops the runtime, and reports LoggedOut or a failure.
                    ui::plan_gate::PlanGateEvent::SignOut => match app.local_chat.clone() {
                        Some(chat) => chat.update(cx, |chat, cx| chat.sign_out(cx)),
                        None => app.show_login(cx),
                    },
                }
            },
        )
        .detach();
        self.screen = Screen::PlanGate(gate);
        cx.notify();
    }

    /// A paid reading returns to this computer's chat.
    fn close_plan_gate(&mut self, cx: &mut Context<Self>) {
        let Some(chat) = self.local_chat.clone() else {
            return;
        };
        self.selected_host = None;
        chat.update(cx, |chat, cx| chat.set_visible(true, cx));
        self.screen = Screen::Chat(chat);
        cx.notify();
    }

    /// Returning to the window is when a plan most likely changed: after
    /// paying on the website, or after a subscription ended elsewhere.
    /// Extra credits bought there show up in the chat from here too.
    fn recheck_plan_on_activation(&mut self, cx: &mut Context<Self>) {
        let stale = self
            .plan_check
            .answered_at
            .is_none_or(|at| at.elapsed() >= PLAN_RECHECK_INTERVAL);
        if matches!(self.screen, Screen::PlanGate(_)) || stale {
            self.check_plan(false, cx);
        }
        let mut chats: Vec<_> = self.local_chat.iter().cloned().collect();
        if let Screen::Chat(chat) = &self.screen {
            chats.push(chat.clone());
        }
        chats.dedup_by_key(|chat| chat.entity_id());
        // This runs from render; read the plans and check models after it.
        cx.defer(move |cx| {
            for chat in chats {
                chat.update(cx, |chat, cx| {
                    chat.refresh_plan_on_return(cx);
                    chat.refresh_models_on_return(cx);
                });
            }
        });
    }

    /// Nicknames and remote pins belong to this desktop's signed-in account,
    /// even while its selected task is on another computer.
    fn load_remote_sidebars(&self, cx: &mut Context<Self>) {
        let (Some(account), Some(local_chat)) = (&self.user_id, &self.local_chat) else {
            return;
        };
        let account = account.clone();
        let owner = local_chat.entity_id();
        let epoch = self.store_load_epoch;
        let backend = self.backend.clone();
        let requested_account = account.clone();
        let load = backend
            .clone()
            .spawn(async move { backend.get_remote_sidebars(&requested_account).await });
        cx.spawn(async move |this, cx| match load.await {
            Ok(Ok(sidebars)) => {
                let _ = this.update(cx, |this, cx| {
                    this.apply_remote_sidebars(epoch, &account, owner, sidebars, cx);
                });
            }
            result => log::warn!("Could not load computer nicknames: {result:?}"),
        })
        .detach();
    }

    fn apply_remote_sidebars(
        &mut self,
        epoch: u64,
        account: &str,
        owner: gpui::EntityId,
        mut sidebars: std::collections::HashMap<String, crate::settings::RemoteSidebarSettings>,
        cx: &mut Context<Self>,
    ) {
        if self.store_load_epoch != epoch
            || !self.store_ready
            || self.backend.store_state() != maple_agent::store::StoreState::Open
            || self.user_id.as_deref() != Some(account)
            || self
                .local_chat
                .as_ref()
                .is_none_or(|chat| chat.entity_id() != owner)
        {
            return;
        }
        // The account projection starts empty on every attach. Entries already
        // present were edited locally while this read was in flight; retain
        // those names while taking the owner's independently stored pins.
        for (key, current) in &self.settings.remote_sidebars {
            sidebars.entry(key.clone()).or_default().display_name = current.display_name.clone();
        }
        self.settings.remote_sidebars = sidebars;
        for (key, computer) in &mut self.remote_computers {
            if let Some(sidebar) = self.settings.remote_sidebars.get(key)
                && !sidebar.display_name.trim().is_empty()
            {
                computer.name = sidebar.display_name.clone();
            }
        }
        if let Screen::Settings(screen) = &self.screen {
            screen.update(cx, |screen, cx| {
                screen.refresh_remote_sidebars(self.settings.remote_sidebars.clone(), cx);
            });
        }
        self.sync_computers(cx);
        cx.notify();
    }

    fn update_computers(&mut self, status: crate::remote::manager::Status, cx: &mut Context<Self>) {
        self.set_remote_enabled(status.enabled, cx);
        let computers = status
            .peers
            .into_iter()
            .filter(|(_, peer)| peer.can_connect)
            .map(|(key, peer)| {
                let alias = self
                    .settings
                    .remote_sidebars
                    .get(&key)
                    .map_or("", |s| s.display_name.as_str());
                let label = ui::remote::computer_name(&key, &peer.name, alias);
                (key, (label, peer.grant))
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        let mut changed =
            !self.remote_inventory_loaded || self.remote_computers.len() != computers.len();
        self.remote_inventory_loaded = true;
        let mut selected_grant_changed = false;
        self.remote_computers
            .retain(|key, _| computers.contains_key(key));
        for (key, (name, grant)) in computers {
            match self.remote_computers.entry(key) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    changed = true;
                    entry.insert(RemoteComputer {
                        name,
                        grant,
                        chat: None,
                        attempt: ConnectionAttempt::Idle,
                    });
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    if entry.get().grant != grant {
                        changed = true;
                        selected_grant_changed |= self.selected_host.as_ref() == Some(entry.key());
                        let computer = entry.get_mut();
                        computer.grant = grant;
                        computer.chat = None;
                        computer.attempt = ConnectionAttempt::Idle;
                    }
                    if entry.get().name != name {
                        changed = true;
                        entry.get_mut().name = name;
                    }
                }
            }
        }
        if selected_grant_changed
            || self
                .selected_host
                .as_ref()
                .is_some_and(|key| !self.remote_computers.contains_key(key))
        {
            self.navigate(
                Navigate {
                    computer: None,
                    destination: Destination::Overview,
                },
                cx,
            );
        }
        if changed {
            self.sync_computers(cx);
        }
        let now = std::time::Instant::now();
        let ready = self
            .remote_computers
            .iter()
            .filter(|(_, computer)| computer.should_connect(now))
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for peer in ready {
            self.connect_computer(peer, true, cx);
        }
        for chat in self.local_chat.iter().chain(
            self.remote_computers
                .values()
                .filter_map(|c| c.chat.as_ref()),
        ) {
            chat.update(cx, |chat, cx| chat.refresh_navigation_if_due(cx));
        }
    }

    fn sync_computers(&mut self, cx: &mut Context<Self>) {
        if !self.remote_inventory_loaded {
            return;
        }
        let Some(local) = &self.local_chat else {
            return;
        };
        let mut computers = vec![
            local
                .read(cx)
                .computer_snapshot(tr("native-this-computer"), cx),
        ];
        for (key, computer) in &self.remote_computers {
            computers.push(match &computer.chat {
                Some(chat) => chat
                    .read(cx)
                    .computer_snapshot(computer.name.clone().into(), cx),
                None => computer.pending(key.clone()),
            });
        }
        let computers = Arc::new(computers);
        for chat in std::iter::once(local).chain(
            self.remote_computers
                .values()
                .filter_map(|c| c.chat.as_ref()),
        ) {
            chat.update(cx, |chat, cx| chat.set_computers(computers.clone(), cx));
        }
    }

    fn schedule_computers_sync(&mut self, cx: &mut Context<Self>) {
        if self.computers_sync_pending {
            return;
        }
        self.computers_sync_pending = true;
        let weak = cx.entity().downgrade();
        cx.defer(move |cx| {
            weak.update(cx, |app, cx| {
                app.computers_sync_pending = false;
                app.sync_computers(cx);
            })
            .ok();
        });
    }

    fn project_owner(
        &self,
        target: &ProjectTarget,
    ) -> Option<(Entity<ChatScreen>, Option<[u8; 16]>)> {
        self.computer_owner(target.computer.as_deref())
    }

    fn computer_owner(
        &self,
        computer: Option<&str>,
    ) -> Option<(Entity<ChatScreen>, Option<[u8; 16]>)> {
        match computer {
            None => self.local_chat.clone().map(|chat| (chat, None)),
            Some(peer) => self.remote_computers.get(peer).and_then(|computer| {
                computer
                    .chat
                    .clone()
                    .map(|chat| (chat, Some(computer.grant)))
            }),
        }
    }

    fn has_chat(&self, id: gpui::EntityId) -> bool {
        self.local_chat
            .as_ref()
            .is_some_and(|chat| chat.entity_id() == id)
            || self.remote_computers.values().any(|computer| {
                computer
                    .chat
                    .as_ref()
                    .is_some_and(|chat| chat.entity_id() == id)
            })
    }

    fn rename_project(
        &mut self,
        source: Entity<ChatScreen>,
        request: ProjectRenameRequest,
        cx: &mut Context<Self>,
    ) {
        // Old screens may finish emitting while sign-out or unpairing removes
        // them. They cannot initiate a mutation for the replacement account.
        let Some(account) = self
            .user_id
            .clone()
            .filter(|_| self.has_chat(source.entity_id()))
        else {
            return;
        };
        let Some((owner, grant)) = self
            .project_owner(&request.target)
            .filter(|(chat, _)| chat.read(cx).project_names_available())
        else {
            source.update(cx, |chat, cx| {
                chat.finish_project_rename(
                    request.target,
                    Err(UiText::key("native-project-unavailable")),
                    cx,
                );
            });
            return;
        };
        let backend = owner.read(cx).execution_backend();
        let pending = PendingProjectRename {
            target: request.target.clone(),
            account: account.clone(),
            owner: owner.entity_id(),
            grant,
            source: source.downgrade(),
        };
        let executor = backend.clone();
        let bridge = ui::task::call(
            &executor,
            async move {
                backend
                    .rename_project_root(&account, request.target.path, request.name)
                    .await
            },
            cx,
            move |app, result, cx| app.complete_project_rename(pending, result, cx),
        );
        ui::task::retain(&self.remote_bridges, bridge);
    }

    fn complete_project_rename(
        &mut self,
        pending: PendingProjectRename,
        result: Result<maple_agent::agent::RecentProjectRoot, String>,
        cx: &mut Context<Self>,
    ) {
        // Never repopulate a removed computer, a new grant, or a replacement
        // account from an old response. No connection or rename is replayed.
        if self.user_id.as_deref() != Some(&pending.account) {
            return;
        }
        let owner = self.project_owner(&pending.target).filter(|(chat, grant)| {
            chat.entity_id() == pending.owner
                && *grant == pending.grant
                && !chat.read(cx).connection_ended()
        });
        let result = match owner {
            Some((owner, _)) => result.map_err(UiText::Raw).map(|root| {
                owner.update(cx, |chat, cx| chat.apply_project_names(vec![root], cx));
                // Publish the accepted name before removing the source's
                // optimistic label, so it never flashes back to the old name.
                self.sync_computers(cx);
            }),
            None => Err(UiText::key("native-project-connection-changed")),
        };
        if let Some(source) = pending.source.upgrade()
            && self.has_chat(source.entity_id())
        {
            source.update(cx, |chat, cx| {
                chat.finish_project_rename(pending.target, result, cx)
            });
        }
    }

    fn task_action(
        &mut self,
        source: Entity<ChatScreen>,
        request: TaskActionRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(account) = self
            .user_id
            .clone()
            .filter(|_| self.has_chat(source.entity_id()))
        else {
            return;
        };
        let Some((owner, grant)) = self
            .computer_owner(request.target.computer.as_deref())
            .filter(|(chat, _)| chat.read(cx).project_names_available())
        else {
            source.update(cx, |chat, cx| {
                chat.sidebar_task_action_notice(UiText::key("native-task-unavailable"), cx);
            });
            return;
        };
        if let TaskAction::Pin(pinned) = request.action {
            owner.update(cx, |chat, cx| {
                chat.set_sidebar_task_pin(&request.target.id, pinned, cx)
            });
            self.sync_computers(cx);
            return;
        }
        if matches!(request.action, TaskAction::SetState(state) if state != maple_agent::agent::AgentTaskState::Active)
        {
            owner.update(cx, |chat, cx| {
                chat.set_sidebar_task_pin(&request.target.id, false, cx)
            });
        }
        let backend = owner.read(cx).execution_backend();
        let pending = PendingTaskAction {
            request: request.clone(),
            account: account.clone(),
            owner: owner.entity_id(),
            grant,
            source: source.downgrade(),
        };
        let executor = backend.clone();
        let bridge = ui::task::call(
            &executor,
            async move {
                let id = &request.target.id;
                match request.action {
                    TaskAction::Rename(name) => {
                        backend.rename_session(&account, id, name).await.map(Some)
                    }
                    TaskAction::SetState(state) => backend
                        .set_session_state(&account, id, state)
                        .await
                        .map(Some),
                    TaskAction::Delete => backend.delete_session(&account, id).await.map(|()| None),
                    TaskAction::Pin(_) => Err("This task action is unavailable.".into()),
                }
            },
            cx,
            move |app, result, cx| app.complete_task_action(pending, result, cx),
        );
        ui::task::retain(&self.remote_bridges, bridge);
    }

    fn complete_task_action(
        &mut self,
        pending: PendingTaskAction,
        result: Result<Option<maple_agent::agent::AgentSessionSummary>, String>,
        cx: &mut Context<Self>,
    ) {
        if self.user_id.as_deref() != Some(&pending.account) {
            return;
        }
        let owner = self
            .computer_owner(pending.request.target.computer.as_deref())
            .filter(|(chat, grant)| {
                chat.entity_id() == pending.owner
                    && *grant == pending.grant
                    && !chat.read(cx).connection_ended()
            });
        let result = match owner {
            Some((owner, _)) => result.map_err(UiText::Raw).map(|session| {
                owner.update(cx, |chat, cx| {
                    chat.apply_sidebar_task_action(
                        &pending.request.target.id,
                        &pending.request.action,
                        session,
                        cx,
                    );
                });
                if matches!(pending.request.action, TaskAction::Delete) {
                    self.forget_deleted_task_target(&pending.request.target, cx);
                }
                self.sync_computers(cx);
            }),
            None => Err(UiText::key("native-task-connection-changed")),
        };
        if let Some(source) = pending.source.upgrade()
            && self.has_chat(source.entity_id())
        {
            source.update(cx, |chat, cx| match result {
                Ok(()) => chat.refresh_sidebar_task_actions(cx),
                Err(message) => chat.sidebar_task_action_notice(message, cx),
            });
        }
    }

    fn navigate(&mut self, request: Navigate, cx: &mut Context<Self>) {
        // A notification click or a computer connecting must not reach a
        // task past the plan gate.
        if matches!(self.screen, Screen::PlanGate(_)) {
            return;
        }
        self.requested_navigation = Some(PendingNavigation {
            request: request.clone(),
            source: self.navigation_source(cx),
        });
        let chat = match &request.computer {
            None => self.local_chat.clone(),
            Some(peer) => self
                .remote_computers
                .get(peer)
                .and_then(|computer| computer.chat.as_ref())
                .filter(|chat| !chat.read(cx).connection_ended())
                .cloned(),
        };
        if let Some(chat) = chat {
            let browse = match &self.screen {
                Screen::Chat(previous) if previous.entity_id() != chat.entity_id() => {
                    Some(previous.read(cx).sidebar_browse_state(cx))
                }
                _ => None,
            };
            for other in self.local_chat.iter().chain(
                self.remote_computers
                    .values()
                    .filter_map(|c| c.chat.as_ref()),
            ) {
                // Same-computer navigation must not look like leaving the
                // screen: the target decides whether to admit the request.
                if other.entity_id() != chat.entity_id() {
                    other.update(cx, |other, cx| {
                        other.cancel_scratch_send(cx);
                        other.set_visible(false, cx);
                    });
                }
            }
            self.retire_settings(cx);
            self.selected_host = request.computer;
            self.screen = Screen::Chat(chat.clone());
            self.parked_chat = None;
            chat.update(cx, |chat, cx| {
                chat.set_visible(true, cx);
                if let Some(browse) = browse {
                    chat.restore_sidebar_browse_state(browse, cx);
                }
                chat.navigate(request.destination, cx);
            });
            self.requested_navigation = None;
            cx.notify();
        } else if let Some(peer) = request.computer {
            self.connect_computer(peer, false, cx);
        }
    }

    fn navigation_source(&self, cx: &gpui::App) -> Option<(gpui::EntityId, u64)> {
        match &self.screen {
            Screen::Chat(chat) => Some((chat.entity_id(), chat.read(cx).navigation_generation())),
            _ => None,
        }
    }

    fn set_remote_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self
            .remote_enabled
            .swap(enabled, std::sync::atomic::Ordering::AcqRel)
            == enabled
        {
            return;
        }
        self.update_tray();
        cx.notify();
    }

    fn connect_computer(&mut self, peer: String, background: bool, cx: &mut Context<Self>) {
        let Some(user_id) = self.user_id.clone() else {
            return;
        };
        let Some(computer) = self.remote_computers.get_mut(&peer) else {
            return;
        };
        // Explicit navigation may retry after either computer was upgraded.
        // Only background discovery uses should_connect's incompatibility gate.
        if matches!(computer.attempt, ConnectionAttempt::Connecting { .. }) {
            if !background && computer.reveal_connection() {
                self.sync_computers(cx);
            }
            return;
        }
        self.next_connection_attempt += 1;
        let attempt = self.next_connection_attempt;
        computer.begin_connect(attempt, background);
        let backend = self.backend.clone();
        let target = peer.clone();
        self.sync_computers(cx);
        let bridge = ui::task::call(
            &self.backend,
            async move { backend.remote(target).await },
            cx,
            move |app, result, cx| {
                if app.user_id.as_deref() != Some(&user_id) {
                    return;
                }
                // Unpairing/re-pairing or signing out discards an old attempt.
                // A late completion never resurrects that computer or its view.
                if !app.remote_computers.get(&peer).is_some_and(|computer| matches!(computer.attempt, ConnectionAttempt::Connecting { id, .. } if id == attempt)) {
                    return;
                }
                match result {
                    Ok(backend) => {
                        let source = backend.clone();
                        let rx = backend.spawn(async move { source.take_events().await });
                        let chat = cx.new(|cx| ChatScreen::new_catalog(backend, user_id, cx));
                        app.subscribe_chat(&chat, cx);
                        let weak = chat.downgrade();
                        cx.spawn(async move |_, cx| {
                            let Some(mut rx) = rx.await.ok().flatten() else {
                                return;
                            };
                            while let Some(event) = rx.recv().await {
                                let mut batch = vec![event];
                                while batch.len() < 256 {
                                    if let Ok(event) = rx.try_recv() {
                                        batch.push(event);
                                    } else {
                                        break;
                                    }
                                }
                                if weak
                                    .update(cx, |chat, cx| chat.handle_service_events(batch, cx))
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        })
                        .detach();
                        if let Some(computer) = app.remote_computers.get_mut(&peer) {
                            computer.chat = Some(chat.clone());
                            computer.attempt = ConnectionAttempt::Idle;
                        }
                        if let Some(pending) = app.requested_navigation.clone()
                            && pending.request.computer.as_deref() == Some(&peer)
                        {
                            if pending.source == app.navigation_source(cx) {
                                app.navigate(pending.request, cx);
                            } else {
                                app.requested_navigation = None;
                            }
                        }
                    }
                    Err(error) => {
                        if let Some(computer) = app.remote_computers.get_mut(&peer) {
                            computer.attempt = ConnectionAttempt::Failed {
                                message: error.clone(),
                                retry_at: std::time::Instant::now()
                                    + std::time::Duration::from_secs(30),
                            };
                        }
                        if app.requested_navigation.as_ref().is_some_and(|pending| {
                            pending.request.computer.as_deref() == Some(&peer)
                        }) && let Screen::Chat(chat) = &app.screen
                        {
                            chat.update(cx, |chat, cx| chat.navigation_notice(error.into(), cx));
                            app.requested_navigation = None;
                        }
                    }
                }
                app.sync_computers(cx);
                cx.notify();
            },
        );
        ui::task::retain(&self.remote_bridges, bridge);
    }

    /// Park the chat screen and show settings.
    fn show_settings(&mut self, section: Section, cx: &mut Context<Self>) {
        let Screen::Chat(chat) = &self.screen else {
            return;
        };
        let backend = self.backend.clone();
        let user_id = self.user_id.clone().unwrap_or_default();
        let settings = self.settings.clone();
        let shortcut_snapshot = self.shortcuts.snapshot();
        let integrations_backend = chat.read(cx).execution_backend();
        chat.update(cx, |chat, cx| chat.set_visible(false, cx));
        let screen = cx.new(|cx| {
            SettingsScreen::new(
                backend,
                integrations_backend,
                user_id,
                settings,
                shortcut_snapshot,
                section,
                cx,
            )
        });
        // Settings starts from the app's plan reading, so the saved look
        // reads as worn before its own billing load answers.
        let held = self.plan_check.reading();
        screen.update(cx, |settings, cx| {
            settings.set_update(self.updater.snapshot(), cx);
            settings.take_plan_answer(held, cx);
        });
        cx.subscribe(
            &screen,
            |_, _, event: &crate::update::UpdateRequested, cx| {
                let action = event.0;
                cx.defer(move |cx| dispatch_update_action(action, cx));
            },
        )
        .detach();
        cx.subscribe(
            &screen,
            |app, emitter, event: &ui::remote::ComputersChanged, cx| {
                if app.is_current_settings_screen(&emitter) {
                    app.update_computers(event.0.clone(), cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            &screen,
            |app, emitter, event: &ui::remote::ComputerNamed, cx| {
                if !app.is_current_settings_screen(&emitter) {
                    return;
                }
                app.settings
                    .remote_sidebars
                    .entry(event.key.clone())
                    .or_default()
                    .display_name = event.name.clone();
                if let Some(computer) = app.remote_computers.get_mut(&event.key) {
                    computer.name = event.name.clone();
                    app.sync_computers(cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            &screen,
            |app: &mut MapleApp, emitter, event: &SettingsClosed, cx| {
                if app.is_current_settings_screen(&emitter) {
                    app.close_settings(event.0.clone(), cx);
                }
            },
        )
        .detach();
        cx.subscribe(&screen, |app: &mut MapleApp, emitter, event: &ui::store_gate::PasswordFormFinished, cx| {
            if matches!(&app.screen, Screen::Settings(active) if active.entity_id() == emitter.entity_id()) {
                app.password_settings_finished(event, cx);
            }
        }).detach();
        cx.subscribe(
            &screen,
            |app, _, _: &ui::store_gate::RetryStorePersistence, cx| {
                app.retry_persistence(cx);
            },
        )
        .detach();
        cx.subscribe(
            &screen,
            |app: &mut MapleApp, emitter, event: &ShortcutSettingsRequested, cx| {
                let result = app.apply_shortcut_change(&event.0, cx);
                let shortcut_overrides = app.settings.shortcut_overrides.clone();
                let snapshot = app.shortcuts.snapshot();
                emitter.update(cx, |screen, cx| {
                    screen.apply_shortcut_result(shortcut_overrides, snapshot, result, cx);
                });
            },
        )
        .detach();
        cx.subscribe(
            &screen,
            |app: &mut MapleApp, emitter, _event: &SignOutRequested, cx| {
                if !app.is_current_settings_screen(&emitter) {
                    return;
                }
                if let Some(chat) = app.local_chat.clone() {
                    chat.update(cx, |chat, cx| chat.sign_out(cx));
                }
            },
        )
        .detach();
        cx.subscribe(
            &screen,
            |app: &mut MapleApp, emitter, _event: &AccountDeleted, cx| {
                if !app.is_current_settings_screen(&emitter) {
                    return;
                }
                // The runtime stopped and the credentials went before the
                // event; the parked chat has nothing left to sign out of.
                app.parked_chat = None;
                app.show_login(cx);
            },
        )
        .detach();
        self.parked_chat = Some(chat.clone());
        self.screen = Screen::Settings(screen);
        cx.notify();
    }

    /// Wire per-chat events: sign-out and the settings gear.
    fn subscribe_chat(&mut self, chat: &Entity<ChatScreen>, cx: &mut Context<Self>) {
        cx.subscribe(chat, |_, _, event: &crate::update::UpdateRequested, cx| {
            let action = event.0;
            cx.defer(move |cx| dispatch_update_action(action, cx));
        })
        .detach();
        cx.subscribe(
            chat,
            |app, _, _: &ui::store_gate::RetryStorePersistence, cx| {
                app.retry_persistence(cx);
            },
        )
        .detach();
        cx.subscribe(chat, |app, _, _: &NavigationChanged, cx| {
            app.schedule_computers_sync(cx)
        })
        .detach();
        cx.subscribe(chat, |app, _, request: &Navigate, cx| {
            app.navigate(request.clone(), cx)
        })
        .detach();
        cx.subscribe(chat, |app, source, request: &ProjectRenameRequest, cx| {
            app.rename_project(source, request.clone(), cx)
        })
        .detach();
        cx.subscribe(chat, |app, source, request: &TaskActionRequest, cx| {
            app.task_action(source, request.clone(), cx)
        })
        .detach();
        cx.subscribe(chat, |app, source, request: &BulkTaskDeleteRequest, cx| {
            app.bulk_task_delete(source, request.clone(), cx)
        })
        .detach();
        cx.subscribe(
            chat,
            |app: &mut MapleApp, emitter, _event: &LoggedOut, cx| {
                if app
                    .local_chat
                    .as_ref()
                    .is_some_and(|chat| chat.entity_id() == emitter.entity_id())
                {
                    app.show_login(cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            chat,
            |app: &mut MapleApp, emitter, event: &SignOutFailed, cx| {
                if app.user_id.as_deref() == Some(event.user_id.as_str())
                    && app
                        .local_chat
                        .as_ref()
                        .is_some_and(|chat| chat.entity_id() == emitter.entity_id())
                {
                    if let Screen::PlanGate(gate) = &app.screen {
                        gate.update(cx, |gate, cx| gate.sign_out_failed(cx));
                    }
                    app.present_store_attention(
                        event.message.clone().into(),
                        StoreAttentionKind::Persistence,
                        true,
                        cx,
                    );
                }
            },
        )
        .detach();
        cx.subscribe(
            chat,
            |app: &mut MapleApp, _emitter, _event: &ui::chat::OpenSettings, cx| {
                app.show_settings(Section::General, cx);
            },
        )
        .detach();
        cx.subscribe(
            chat,
            |app: &mut MapleApp, _emitter, event: &ui::settings::OpenSettingsSection, cx| {
                app.show_settings(event.0, cx);
            },
        )
        .detach();
    }

    fn is_current_settings_screen(&self, screen: &Entity<SettingsScreen>) -> bool {
        matches!(&self.screen, Screen::Settings(active) if active.entity_id() == screen.entity_id())
    }

    /// Restore the parked chat screen, applying any changed defaults.
    fn close_settings(&mut self, updated: crate::settings::AppSettings, cx: &mut Context<Self>) {
        self.take_back_settings(updated, cx);
        if let Some(chat) = self.parked_chat.take() {
            chat.update(cx, |chat, cx| chat.set_visible(true, cx));
            self.screen = Screen::Chat(chat);
        }
        cx.notify();
    }

    /// Settings is about to be replaced by another screen (a notification,
    /// signing out, another account): keep what it changed, as Back does.
    fn retire_settings(&mut self, cx: &mut Context<Self>) {
        if let Screen::Settings(settings) = &self.screen {
            let snapshot = settings.read(cx).settings_snapshot();
            self.take_back_settings(snapshot, cx);
        }
    }

    /// What Settings changed comes back however it is left: its settings,
    /// its latest plan reading, and the saved look as that plan allows it,
    /// which also ends a preview.
    fn take_back_settings(
        &mut self,
        mut updated: crate::settings::AppSettings,
        cx: &mut Context<Self>,
    ) {
        self.adopt_settings_plan(cx);
        // A close event can have been queued before the owner refreshed mode.
        // Only the authoritative store snapshot may change this derived field.
        updated.store_password_mode = self.settings.store_password_mode;
        // A queued close may predate account-presentation hydration. Nickname
        // edits are forwarded separately and must not be replaced by that copy.
        updated.remote_sidebars = self.settings.remote_sidebars.clone();
        self.settings = updated;
        // Already on screen, the look is left to finish any fade it is in.
        let wear = self.wearable_theme();
        if ui::theme::previewing() || ui::theme::preference() != wear {
            ui::theme::transition_to(wear, cx);
        }
        ui::typography::apply(
            ui::typography::ChatFontFamily::parse(&self.settings.chat_font_family),
            self.settings.chat_font_size,
        );
        for chat in self.local_chat.iter().chain(
            self.remote_computers
                .values()
                .filter_map(|c| c.chat.as_ref()),
        ) {
            chat.update(cx, |chat, cx| chat.apply_defaults(&self.settings, cx));
        }
    }

    /// Take Settings' plan reading back if its request is newer than the
    /// app's: Settings began with the app's and settled every answer since
    /// against its own billing loads.
    fn adopt_settings_plan(&mut self, cx: &mut Context<Self>) {
        if let Screen::Settings(settings) = &self.screen {
            let held = settings.read(cx).plan_reading();
            self.plan_check.take(held, self.user_id.clone());
        }
    }

    fn apply_shortcut_change(
        &mut self,
        change: &ShortcutSettingsChange,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let mut overrides = self.settings.shortcut_overrides.clone();
        crate::shortcuts::migrate_renamed_slots(&mut overrides);
        match change {
            ShortcutSettingsChange::Set {
                slot_id,
                sequence,
                disable_conflicts,
            } => {
                for conflict in disable_conflicts {
                    if conflict != slot_id {
                        overrides.insert(conflict.clone(), None);
                    }
                }
                overrides.insert(slot_id.clone(), Some(sequence.clone()));
            }
            ShortcutSettingsChange::Disable { slot_id } => {
                overrides.insert(slot_id.clone(), None);
            }
            ShortcutSettingsChange::Reset { slot_id } => {
                overrides.remove(slot_id);
            }
            ShortcutSettingsChange::ResetAll => overrides.clear(),
        }

        self.shortcuts.replace(&overrides, cx)?;
        self.settings.shortcut_overrides = overrides.clone();
        crate::settings::update_settings_in_background(move |settings| {
            settings.shortcut_overrides = overrides;
        });
        Ok(())
    }
}

impl Render for MapleApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        static FIRST_RENDER: std::sync::Once = std::sync::Once::new();
        FIRST_RENDER.call_once(|| {
            log::debug!("startup: first render at {} ms", crate::startup_elapsed());
        });
        let locale = ui::i18n::current_locale();
        if self.native_locale.as_ref() != Some(&locale) {
            self.native_locale = Some(locale);
            ui::menus::install(cx);
            self.update_tray();
            self.sync_computers(cx);
        }
        self.present_pending_store_attention(window, cx);
        // Activation changes force a redraw, so a return shows up here.
        let was_active = std::mem::replace(
            &mut self.plan_check.window_active,
            window.is_window_active(),
        );
        if self.plan_check.window_active && !was_active {
            self.recheck_plan_on_activation(cx);
        }
        remember_window_state(window, cx);
        // A preview belongs to Settings, and every way out of Settings ends
        // it; should one outlive Settings anyway, the saved look comes back.
        if ui::theme::previewing() && !matches!(self.screen, Screen::Settings(_)) {
            let wear = self.wearable_theme();
            cx.defer(move |cx| ui::theme::transition_to(wear, cx));
        }
        ui::theme::sync_window(window, cx);
        let titlebar = self.titlebar.clone();
        // The screen fades in when it changes kind; the first screen and a
        // screen that only re-renders draw at once.
        let screen_kind = if self.updater.restart_path().is_some() {
            "restart"
        } else {
            match &self.screen {
                Screen::Restoring => "restoring",
                Screen::StoreGate(_) => "store-gate",
                Screen::Login(_) => "login",
                Screen::Chat(_) => "chat",
                Screen::Settings(_) => "settings",
                Screen::PlanGate(_) => "plan-gate",
            }
        };
        let root = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            // What shows while a screen fades in. Without it the fade starts
            // from the window's own backdrop, which is black: a dark flash
            // on every screen change.
            .bg(gpui::rgb(ui::theme::bg_app()))
            .font_family(crate::assets::FONT_BODY)
            // The default for any text that sets no color of its own.
            // GPUI's own default is black, which vanishes on the dark
            // surfaces, so every omission used to be a dark-mode bug.
            .text_color(gpui::rgb(ui::theme::text_primary()))
            // Chrome default 14 px (`text_sm`). Chat reading size is set
            // on transcript/composer via `typography::chat_reading`.
            .text_sm()
            .child(titlebar)
            .child(ui::motion::swap_in(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .debug_selector(|| "maple-page".to_string())
                    .child(if self.updater.restart_path().is_some() {
                        div()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .p_6()
                            .child(div().text_xl().child(tr("native-installed")))
                            .child(ui::settings::presentation::update_label(
                                &self.updater.snapshot(),
                                &self.native_messages,
                            ))
                            .child(
                                ui::widgets::primary_button("restart-installed-update")
                                    .child(gpui::text!(tr("native-restart")))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.update_action(
                                            crate::update::UpdateAction::Relaunch,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                ui::widgets::secondary_button("quit-installed-update")
                                    .child(gpui::text!(tr("native-quit-maple")))
                                    .on_click(|_, _, cx| quit_app(cx)),
                            )
                            .into_any_element()
                    } else {
                        match &self.screen {
                            Screen::Restoring => restoring_view().into_any_element(),
                            Screen::StoreGate(gate) => gate.clone().into_any_element(),
                            Screen::Login(login) => login.clone().into_any_element(),
                            Screen::Chat(chat) => chat.clone().into_any_element(),
                            Screen::Settings(screen) => screen.clone().into_any_element(),
                            Screen::PlanGate(gate) => gate.clone().into_any_element(),
                        }
                    }),
                "maple-screen",
                screen_kind,
            ));
        // The Quit confirmation and the native dialogs float in their own OS
        // windows; dim this window behind them so each reads as on top of
        // the app, with the same scrim the in-app dialogs use.
        let dialog_open = cx.try_global::<QuitPromptOpen>().is_some_and(|open| open.0)
            || cx
                .try_global::<NativeDialogsOpen>()
                .is_some_and(|open| open.0 > 0);
        root.when(dialog_open, |root| {
            root.child(
                div()
                    .id("quit-scrim")
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .occlude()
                    .bg(ui::theme::scrim()),
            )
        })
    }
}

#[cfg(all(test, feature = "proxy"))]
mod local_api_tests;
#[cfg(target_os = "macos")]
mod native_quit;
#[cfg(target_os = "macos")]
mod native_redraw;
#[cfg(target_os = "macos")]
mod native_window;

fn persistence_feedback_message(
    failure: &maple_agent::store::PersistenceFailure,
    open: bool,
) -> UiText {
    use maple_agent::store::PersistenceFailureReason;
    UiText::key(match (failure.reason, open) {
        (PersistenceFailureReason::DiskFull, false) => "native-disk-full-unopened",
        (PersistenceFailureReason::DiskFull, true) => "native-disk-full-open",
        (PersistenceFailureReason::SaveFailed, _) => "native-save-failed-open",
    })
}

#[derive(Debug, Clone, serde::Deserialize)]
struct DesktopStoreStatus {
    state: maple_agent::store::StoreState,
    mode: String,
    setup_operation_id: Option<String>,
    store_id: Option<String>,
    #[serde(default)]
    completion_notice: Option<StoreCompletionNotice>,
    #[serde(default)]
    mode_change_notice: Option<ModeChangeNotice>,
    #[serde(default)]
    persistence_status: maple_agent::store::PersistenceStatus,
    #[serde(default)]
    local_api_running: bool,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct StoreCompletionNotice {
    #[serde(flatten)]
    operation: ui::store_gate::StoreOperationNotice,
    #[serde(default)]
    inline_password_success: bool,
    #[serde(default)]
    ui_operation_id: Option<String>,
    #[serde(default)]
    mode_notice_id: Option<String>,
}
type ModeChangeNotice = maple_agent::store::lifecycle::StoreModeNotice;
impl DesktopStoreStatus {
    fn matches_pending_password_operation(&self, pending: Option<&str>) -> bool {
        pending.is_some()
            && self.completion_notice.as_ref().is_some_and(|notice| {
                notice.inline_password_success && notice.ui_operation_id.as_deref() == pending
            })
    }
    fn reconcile_password_completion_notice(
        &self,
        seen_operation: &mut Option<String>,
        visible: &mut Option<UiText>,
        visible_is_error: &mut bool,
        busy_recipient: bool,
        handled_operation: Option<&str>,
    ) -> bool {
        if let Some(notice) = &self.completion_notice
            && notice.inline_password_success
        {
            if handled_operation == Some(notice.operation.operation_id.as_str()) {
                if seen_operation.as_deref() == Some(notice.operation.operation_id.as_str()) {
                    let changed = visible.take().is_some() || *visible_is_error;
                    *visible_is_error = false;
                    return changed;
                }
                if visible.is_none() {
                    *seen_operation = Some(notice.operation.operation_id.clone());
                }
                // A delayed status for our success cannot clear a different
                // operation's current error or synchronization warning.
                return false;
            }
            if busy_recipient {
                // Defer, rather than consume: if the form or its reply is
                // lost, the next poll without a recipient shows the fallback.
                return false;
            }
        }
        self.reconcile_completion_notice(seen_operation, visible, visible_is_error)
    }
    fn reconcile_completion_notice(
        &self,
        seen_operation: &mut Option<String>,
        visible: &mut Option<UiText>,
        visible_is_error: &mut bool,
    ) -> bool {
        if let Some(message) = self.fresh_completion_notice(seen_operation) {
            *visible = Some(message);
            *visible_is_error = self
                .completion_notice
                .as_ref()
                .is_some_and(|notice| notice.operation.is_error);
            return true;
        }
        // Successful unlock intentionally has no completion notice. Clear only
        // a previously displayed operational error when the host now reports
        // Open without that failure latch. Durable mode notices and successful
        // synchronization warnings are managed separately and remain visible.
        if self.state == maple_agent::store::StoreState::Open
            && self.completion_notice.is_none()
            && *visible_is_error
        {
            *visible = None;
            *visible_is_error = false;
            return true;
        }
        false
    }

    fn current_mode_notice(&self) -> Option<&ModeChangeNotice> {
        self.mode_change_notice.as_ref().filter(|notice| {
            self.state == maple_agent::store::StoreState::Open
                && self.store_id.as_deref() == Some(notice.store_id.as_str())
        })
    }

    fn fresh_completion_notice(&self, seen_operation: &mut Option<String>) -> Option<UiText> {
        let notice = self.completion_notice.as_ref()?;
        if seen_operation.as_deref() == Some(notice.operation.operation_id.as_str()) {
            return None;
        }
        *seen_operation = Some(notice.operation.operation_id.clone());
        (notice.operation.is_error || notice.operation.requires_attention)
            .then(|| notice.operation.presentation())
    }

    fn keeps_resident(&self) -> bool {
        self.local_api_running
            || (self.mode == "password" && self.state == maple_agent::store::StoreState::Open)
            || self.state == maple_agent::store::StoreState::Maintenance
            || self.setup_operation_id.is_some()
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
struct HostActivity {
    acp_clients: usize,
    running_tasks: usize,
    remote_controllers: usize,
    #[serde(default)]
    background_tasks: usize,
    #[serde(default)]
    local_api_running: bool,
    #[serde(default)]
    local_api_requests: usize,
}
impl HostActivity {
    fn needs_confirmation(&self) -> bool {
        self.acp_clients > 0
            || self.running_tasks > 0
            || self.remote_controllers > 0
            || self.background_tasks > 0
            || self.local_api_running
            || self.local_api_requests > 0
    }
}

#[derive(Clone)]
struct DesktopLifecycle {
    backend: Arc<AgentBackend>,
    updater: crate::update::Controller,
    remote_enabled: Arc<std::sync::atomic::AtomicBool>,
    store_resident: Arc<std::sync::atomic::AtomicBool>,
    can_background: bool,
    closing: std::rc::Rc<std::cell::Cell<bool>>,
    quit_completed: std::rc::Rc<std::cell::Cell<bool>>,
    quit_requested: std::rc::Rc<std::cell::Cell<bool>>,
    frontend_detached: std::rc::Rc<std::cell::Cell<bool>>,
    #[cfg(target_os = "windows")]
    update_restart_pending: std::rc::Rc<std::cell::Cell<bool>>,
}
impl gpui::Global for DesktopLifecycle {}

/// Recheck final effects: an earlier Quit cannot exit an installation.
fn may_finish_quit(cx: &App) -> bool {
    !cx.try_global::<DesktopLifecycle>().is_some_and(|state| {
        state.updater.restart_path().is_none()
            && state.updater.snapshot().state == crate::update::State::Installing
    })
}

fn restart_installed_update(path: PathBuf, cx: &mut App) {
    let Some(state) = cx.try_global::<DesktopLifecycle>().cloned() else {
        log::warn!("update restart skipped: reason=missing-lifecycle");
        return;
    };
    if state.updater.restart_path().as_ref() != Some(&path)
        || !state.backend.is_retired_after_update()
    {
        log::warn!("update restart skipped: reason=uncommitted-or-active-backend");
        return;
    }
    #[cfg(target_os = "windows")]
    {
        if state.update_restart_pending.replace(true) {
            return;
        }
        // Signature/tree verification can touch disk and trust services. Keep
        // it off the UI thread; repeated clicks share this one restart attempt.
        // Native argv and exact process waiting avoid shell path interpolation.
        let restart_path = path.clone();
        let restart = cx.background_executor().spawn(async move {
            crate::windows_bootstrap::schedule_restart(&restart_path, crate::profile::PROFILE)
        });
        cx.spawn(async move |cx| {
            let result = restart.await;
            cx.update(|cx| {
                if let Err(error) = result {
                    state.update_restart_pending.set(false);
                    log::error!("Windows update restart could not start: {error}");
                    show_update_about(cx);
                    return;
                }
                if state.updater.restart_path().as_ref() == Some(&path)
                    && state.backend.is_retired_after_update()
                {
                    state.quit_completed.set(true);
                    cx.quit();
                }
            });
        })
        .detach();
    }
    #[cfg(not(target_os = "windows"))]
    {
        state.quit_completed.set(true);
        log::info!("update restart invoking gpui restart");
        #[cfg(target_os = "macos")]
        native_quit::allow_update_restart();
        cx.set_restart_path(path);
        cx.restart();
        #[cfg(target_os = "macos")]
        native_quit::finish_update_restart();
    }
}

fn finish_quit(cx: &mut App) {
    if !may_finish_quit(cx) {
        cancel_native_quit();
        show_update_about(cx);
        return;
    }
    #[cfg(target_os = "macos")]
    native_quit::complete(cx);
    #[cfg(not(target_os = "macos"))]
    cx.quit();
}

/// Menu, keyboard, tray and AppKit all enter the same coordinator. The
/// frontend remains alive until settings commit and the host releases owner.lock.
fn quit_app(cx: &mut App) {
    #[cfg(target_os = "macos")]
    if let Some(startup) = cx
        .try_global::<GuardedStartupFailure>()
        .map(|state| state.0.clone())
    {
        startup.update(cx, |startup, cx| startup.request_close(cx));
        return;
    }
    let Some(state) = cx.try_global::<DesktopLifecycle>().cloned() else {
        finish_quit(cx);
        return;
    };
    if state.updater.restart_path().is_some() && state.backend.is_retired_after_update() {
        // A committed install retired old-build RPCs and deliberately retains
        // owner.lock until process exit. Never probe or stop that host again.
        state.quit_completed.set(true);
        finish_quit(cx);
        return;
    }
    if !may_finish_quit(cx) {
        cancel_native_quit();
        show_update_about(cx);
        return;
    }
    // Once a soft close has committed its intentional detach, finishing that
    // frontend exit wins. It must never be reported as a completed host stop.
    if state.frontend_detached.get() {
        return;
    }
    state.quit_requested.set(true);
    if state.closing.replace(true) {
        return;
    }
    let backend = state.backend.clone();
    let activity = backend.clone().spawn(async move {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            backend.local_control::<HostActivity>("host_status", ()),
        )
        .await
        .map_err(|_| "The host did not answer its activity check".to_string())?
    });
    cx.spawn(async move |cx| match activity.await {
        Ok(Ok(activity)) if activity.needs_confirmation() || debug_quit_prompt_loop() => {
            cx.update(|cx| show_quit_prompt(QuitPromptKind::Confirm(activity), cx));
        }
        Ok(Ok(_)) => cx.update(|cx| drain_and_quit(state, cx)),
        result => {
            log::warn!("Could not check Maple host before Quit: {result:?}");
            cx.update(|cx| show_quit_prompt(QuitPromptKind::UnknownActivity, cx));
        }
    })
    .detach();
}

fn drain_and_quit(state: DesktopLifecycle, cx: &mut App) {
    // A locked startup window must not save its temporary/default geometry
    // over the encrypted preferences it has not loaded.
    if state.backend.store_state() == maple_agent::store::StoreState::Open {
        persist_window_state();
    }
    let backend = state.backend.clone();
    let stop = backend.clone().spawn(async move {
        let flush_backend = backend.clone();
        finish_quit_shutdown(
            flush_frontend_state(&flush_backend),
            crate::host::host_has_stopped(backend.api_url()),
            crate::host::request_stop(backend.api_url()),
        )
        .await
    });
    cx.spawn(async move |cx| match stop.await {
        Ok(Ok(())) => cx.update(|cx| {
            if !may_finish_quit(cx) {
                state.closing.set(false);
                cancel_native_quit();
                show_update_about(cx);
                return;
            }
            state.quit_completed.set(true);
            #[cfg(target_os = "macos")]
            native_quit::complete(cx);
            #[cfg(not(target_os = "macos"))]
            cx.quit();
        }),
        result => {
            state.closing.set(false);
            cancel_native_quit();
            log::warn!("Could not complete Maple host shutdown: {result:?}");
            cx.update(|cx| show_quit_warning(UiText::key("native-quit-not-stopped"), cx));
        }
    })
    .detach();
}

/// Flush presentation edits before either an explicit host stop or an
/// intentional frontend-only detach. Neither path may lose pending settings.
pub(crate) async fn flush_frontend_state(backend: &Arc<AgentBackend>) -> Result<(), String> {
    // A browser handoff holds the account writer while it waits. Cancellation
    // deliberately bypasses that writer in the host.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        backend.local_control::<()>("cancel_oauth", ()),
    )
    .await
    .map_err(|_| "Maple could not cancel sign-in before quitting".to_string())??;
    crate::settings::flush_pending().await?;
    if backend.store_state() == maple_agent::store::StoreState::Open {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            backend.flush_ui_settings(),
        )
        .await
        .map_err(|_| "Maple could not save settings before quitting".to_string())??;
    }
    Ok(())
}

/// A plain, nonresident window close detaches this frontend. Other clients and
/// the host's ordinary idle policy retain ownership of their work.
fn detach_and_close(state: DesktopLifecycle, cx: &mut App) {
    let backend = state.backend.clone();
    let flush = backend
        .clone()
        .spawn(async move { flush_frontend_state(&backend).await });
    cx.spawn(async move |cx| {
        match flush.await {
            Ok(Ok(())) => cx.update(|cx| {
                #[cfg(target_os = "macos")]
                let native_quit_pending = native_quit::is_pending();
                #[cfg(not(target_os = "macos"))]
                let native_quit_pending = false;
                if state.quit_requested.get() || native_quit_pending {
                    // Quit accepted during the save barrier takes priority
                    // while this frontend is still attached to its host.
                    state.closing.set(false);
                    quit_app(cx);
                    return;
                }
                // Commit on the UI thread, without an intervening await. A
                // later Quit cannot turn this detach into a profile-wide stop.
                state.frontend_detached.set(true);
                let detach = state.backend.detach();
                cx.spawn(async move |cx| {
                    if let Err(error) = detach.await {
                        log::warn!("Maple frontend detach ended before acknowledgement: {error}");
                    }
                    cx.update(|cx| {
                        #[cfg(target_os = "macos")]
                        native_quit::complete_frontend_detach(cx);
                        #[cfg(not(target_os = "macos"))]
                        cx.quit();
                    });
                })
                .detach();
            }),
            result => {
                state.closing.set(false);
                cancel_native_quit();
                log::warn!("Could not save Maple settings before closing its window: {result:?}");
                cx.update(|cx| show_quit_warning(UiText::key("native-close-save-failed"), cx));
            }
        }
    })
    .detach();
}

/// A prior accepted Stop can finish after its ownership wait timed out. The
/// frontend can still cache Open, so a retry's save probe may hit a disconnected
/// socket. Only authoritative owner release lets that retry complete. Failed
/// saves with a live or unverified owner never cause another Stop or discard.
async fn finish_quit_shutdown<Flush, Stopped, Stop>(
    flush: Flush,
    stopped: Stopped,
    stop: Stop,
) -> Result<(), String>
where
    Flush: std::future::Future<Output = Result<(), String>>,
    Stopped: std::future::Future<Output = Result<bool, String>>,
    Stop: std::future::Future<Output = Result<(), String>>,
{
    match flush.await {
        Ok(()) => stop.await,
        Err(error) => match stopped.await {
            Ok(true) => Ok(()),
            Ok(false) | Err(_) => Err(error),
        },
    }
}

fn cancel_native_quit() {
    #[cfg(target_os = "macos")]
    native_quit::cancel();
}

fn cancel_quit(cx: &mut App) {
    if let Some(state) = cx.try_global::<DesktopLifecycle>() {
        state.closing.set(false);
        state.quit_requested.set(false);
    }
    cancel_native_quit();
}

/// wgpu reports a GPU stack that failed to load only as an empty backend set,
/// and one that loaded without usable adapters as "No GPU adapter found". On
/// Linux both usually mean the host's Vulkan/OpenGL driver is missing or old.
fn main_window_failure(error: &impl std::fmt::Display) -> String {
    let detail = format!("{error:#}");
    if cfg!(target_os = "linux")
        && (detail.contains("Failed to create surface") || detail.contains("No GPU adapter found"))
    {
        format!(
            "failed to open main window: {detail}\n\
             Maple could not find a usable Vulkan or OpenGL GPU driver. Check that \
             your graphics driver (Mesa or the vendor driver) and the Vulkan loader \
             are installed and up to date. Run with VK_LOADER_DEBUG=error,warn,driver \
             to see why a driver did not load."
        )
    } else {
        format!("failed to open main window: {detail}")
    }
}

/// Extra outer-frame height for windows with an opaque system titlebar: GPUI
/// sizes `WindowBounds::Windowed` by the outer frame (including ~28px macOS /
/// ~32px Windows titlebar chrome), so dialog heights reserve this room above
/// their content area.
const OPAQUE_TITLEBAR_HEIGHT: f32 = 32.;

/// Holds the in-flight `open_window` task for the Quit prompt so opening a
/// newer prompt cancels a still-pending older open instead of stacking two.
struct QuitPromptOpenTask(#[allow(dead_code)] gpui::Task<()>);
impl gpui::Global for QuitPromptOpenTask {}

/// A separate window also works when Quit comes from a tray with no open window.
fn show_quit_prompt(kind: QuitPromptKind, cx: &mut App) {
    // Only one confirmation belongs on screen. A fresh Quit can race the
    // debug loop's reopen timer, and a failed drain supersedes a Confirm,
    // so close any prompt already open and cancel any pending open first.
    for handle in cx.windows() {
        let _ = handle.update(cx, |_, window, cx| {
            if let Some(prompt) = window.root::<QuitPrompt>().flatten() {
                prompt.update(cx, |prompt, cx| prompt.close(window, cx));
            }
        });
    }
    let height = match &kind {
        QuitPromptKind::Failed(_) => 340.,
        _ => 300.,
    };
    let bounds = Bounds::centered(
        None,
        size(px(520.), px(height + OPAQUE_TITLEBAR_HEIGHT)),
        cx,
    );
    let reopen_kind = kind.clone();
    let open = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // X11 WM_CLASS and Wayland app_id must match the packaged desktop
            // entry so this dialog groups with Maple's other windows.
            app_id: Some(crate::profile::BUNDLE_ID.to_string()),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(crate::profile::DISPLAY_NAME.into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        |window, cx| {
            let prompt = cx.new(|_| QuitPrompt {
                kind,
                messages: Default::default(),
            });
            // The prompt can be the only window, before startup opens one.
            window
                .observe_window_appearance(|_window, cx| cx.refresh_windows())
                .detach();
            window.on_window_should_close(cx, move |_, cx| {
                cancel_quit(cx);
                set_quit_prompt_open(false, cx);
                reopen_quit_prompt_after_close(reopen_kind.clone(), cx);
                true
            });
            prompt
        },
    );
    let task = cx.spawn(async move |cx| {
        let opened = open.await;
        cx.update(|cx| match opened {
            Ok(_) => {
                set_quit_prompt_open(true, cx);
                cx.activate(true);
            }
            Err(error) => {
                cancel_quit(cx);
                log::error!("Could not show Quit confirmation: {error}");
            }
        });
    });
    cx.set_global(QuitPromptOpenTask(task));
}

fn show_quit_warning(message: UiText, cx: &mut App) {
    show_quit_prompt(QuitPromptKind::Failed(message), cx);
}

/// Debug builds (never tests, never release) confirm every Quit and bring the
/// prompt back after it is dismissed when MAPLE_DEBUG_QUIT_LOOP is set, so the
/// dialog can be exercised without live host activity. The opt-in keeps
/// ordinary debug builds quittable; release and test binaries keep today's
/// behavior.
fn debug_quit_prompt_loop() -> bool {
    cfg!(debug_assertions) && !cfg!(test) && std::env::var_os("MAPLE_DEBUG_QUIT_LOOP").is_some()
}

/// The [`debug_quit_prompt_loop`] test loop: re-open the Quit prompt shortly
/// after it is dismissed. A no-op in release builds and tests.
fn reopen_quit_prompt_after_close(kind: QuitPromptKind, cx: &mut App) {
    if !debug_quit_prompt_loop() {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(400))
            .await;
        cx.update(|cx| show_quit_prompt(kind, cx));
    })
    .detach();
}

/// The prompt's body: the host's live work as one sentence, then
/// what quitting does with it. Zero counts are omitted; the local API joins
/// the second sentence when its listener is running.
fn quit_activity_body(
    activity: &HostActivity,
    messages: &ui::i18n::MessageCache,
) -> gpui::SharedString {
    let mut items: Vec<String> = Vec::new();
    for (count, key) in [
        (activity.running_tasks, "native-quit-item-tasks"),
        (activity.acp_clients, "native-quit-item-editors"),
        (activity.remote_controllers, "native-quit-item-controllers"),
        (activity.background_tasks, "native-quit-item-jobs"),
        (activity.local_api_requests, "native-quit-item-requests"),
    ] {
        if count > 0 {
            items.push(messages.get(key, [("count", count.into())]).to_string());
        }
    }
    let api = if activity.local_api_running {
        tr("native-quit-api-clause").to_string()
    } else {
        String::new()
    };
    let count = items.len();
    let item_args = ["a", "b", "c", "d", "e"]
        .into_iter()
        .zip(items)
        .map(|(name, item)| (name, item.into()));
    messages.get(
        "native-quit-activity",
        [("count", count.into()), ("api", api.into())]
            .into_iter()
            .chain(item_args),
    )
}

#[derive(Clone)]
enum QuitPromptKind {
    Confirm(HostActivity),
    UnknownActivity,
    Failed(UiText),
}

/// Whether the Quit confirmation window is on screen, so the main window
/// dims behind it with the same scrim the in-app dialogs use.
struct QuitPromptOpen(bool);
impl gpui::Global for QuitPromptOpen {}

/// Mark the Quit confirmation open or closed and redraw the main window,
/// whose scrim follows the prompt.
fn set_quit_prompt_open(open: bool, cx: &mut App) {
    if cx.try_global::<QuitPromptOpen>().map(|flag| flag.0) != Some(open) {
        cx.set_global(QuitPromptOpen(open));
        for handle in cx.windows() {
            let _ = handle.update(cx, |_, window, cx| {
                if let Some(app) = window.root::<MapleApp>().flatten() {
                    app.update(cx, |_, cx| cx.notify());
                }
            });
        }
    }
}
/// One action of a [`NativeDialog`]: the calm choice renders as a quiet
/// ghost pill and the recovery as the single accent pill, as in the Quit
/// prompt.
pub(crate) struct NativeDialogButton {
    id: &'static str,
    label: gpui::SharedString,
    accent: bool,
}

impl NativeDialogButton {
    fn calm(id: &'static str, label: gpui::SharedString) -> Self {
        Self {
            id,
            label,
            accent: false,
        }
    }
    fn accent(id: &'static str, label: gpui::SharedString) -> Self {
        Self {
            id,
            label,
            accent: true,
        }
    }
}

/// How many [`NativeDialog`] windows are on screen, so the main window dims
/// behind them with the same scrim the Quit prompt uses.
struct NativeDialogsOpen(u32);
impl gpui::Global for NativeDialogsOpen {}

fn set_native_dialogs_open(delta: i32, cx: &mut App) {
    let open = cx.try_global::<NativeDialogsOpen>().map_or(0, |n| n.0);
    let next = open.saturating_add_signed(delta);
    if next != open {
        if next == 0 {
            cx.remove_global::<NativeDialogsOpen>();
        } else {
            cx.set_global(NativeDialogsOpen(next));
        }
        for handle in cx.windows() {
            let _ = handle.update(cx, |_, window, cx| {
                if let Some(app) = window.root::<MapleApp>().flatten() {
                    app.update(cx, |_, cx| cx.notify());
                }
            });
        }
    }
}

/// The app's OS alerts, redrawn in the Quit prompt's language: an Array
/// headline, one plain passage, and the actions as quiet pills in their own
/// small window, with the main window dimmed behind it. A click answers its
/// index; closing the window answers nothing, as dismissing the OS alert
/// did; Escape answers the calm action.
struct NativeDialog {
    headline: gpui::SharedString,
    body: gpui::SharedString,
    buttons: Vec<NativeDialogButton>,
    focus: Vec<gpui::FocusHandle>,
    default_index: usize,
    answer: Option<tokio::sync::oneshot::Sender<usize>>,
    closed: bool,
}

impl NativeDialog {
    #[cfg(test)]
    fn view(
        headline: gpui::SharedString,
        body: gpui::SharedString,
        buttons: Vec<NativeDialogButton>,
        answer: Option<tokio::sync::oneshot::Sender<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::Entity<Self> {
        Self::view_with_default(headline, body, buttons, 0, answer, window, cx)
    }

    fn view_with_default(
        headline: gpui::SharedString,
        body: gpui::SharedString,
        buttons: Vec<NativeDialogButton>,
        default_index: usize,
        answer: Option<tokio::sync::oneshot::Sender<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::Entity<Self> {
        let default_index = default_index.min(buttons.len().saturating_sub(1));
        let focus = buttons.iter().map(|_| cx.focus_handle()).collect();
        let dialog = cx.new(|_| Self {
            headline,
            body,
            buttons,
            focus,
            default_index,
            answer,
            closed: false,
        });
        // Keyboard users land on the default dismissal action, as the OS
        // alert's default button was the safe one.
        if let Some(initial) = dialog.read(cx).focus.get(default_index).cloned() {
            window.focus(&initial, cx);
        }
        dialog
    }

    fn respond(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(answer) = self.answer.take() {
            let _ = answer.send(index);
        }
        self.close(window, cx);
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.closed {
            self.closed = true;
            set_native_dialogs_open(-1, cx);
        }
        window.remove_window();
    }
}

impl Render for NativeDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        ui::theme::sync_window(window, cx);
        let mut actions = div()
            .mt_4()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_2();
        for (index, button) in self.buttons.iter().enumerate() {
            let focus = self.focus[index].clone();
            let pill = if button.accent {
                ui::widgets::primary_button(button.id)
            } else {
                ui::widgets::ghost_button(button.id)
            };
            actions = actions.child(
                pill.debug_selector(move || button.id.to_string())
                    .track_focus(&focus)
                    .focus_visible(ui::widgets::focus_ring)
                    .child(gpui::text!(button.label.clone()))
                    .on_click(cx.listener(move |dialog, _, window, cx| {
                        dialog.respond(index, window, cx);
                    })),
            );
        }
        div()
            .id("native-dialog")
            .role(gpui::Role::Dialog)
            .aria_label(self.headline.clone())
            .size_full()
            .flex()
            .flex_col()
            .px(px(36.))
            .pt(px(20.))
            .pb(px(28.))
            .bg(gpui::rgb(ui::theme::bg_elevated()))
            .font_family(crate::assets::FONT_BODY)
            .text_color(gpui::rgb(ui::theme::text_primary()))
            .on_key_down(
                cx.listener(|dialog, event: &gpui::KeyDownEvent, window, cx| {
                    let focused = dialog
                        .focus
                        .iter()
                        .position(|handle| handle.is_focused(window));
                    match (event.keystroke.key.as_str(), focused) {
                        ("escape", _) => dialog.respond(dialog.default_index, window, cx),
                        ("tab", Some(current)) => {
                            let next = (current + 1) % dialog.focus.len();
                            window.focus(&dialog.focus[next], cx);
                        }
                        ("enter" | "space" | " ", Some(current))
                            if !event.keystroke.modifiers.modified() =>
                        {
                            dialog.respond(current, window, cx);
                        }
                        _ => {}
                    }
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .font_family(crate::assets::FONT_DISPLAY)
                    .text_size(px(40.))
                    .line_height(px(42.))
                    .text_color(gpui::rgb(ui::theme::text_heading()))
                    .child(gpui::text!(self.headline.clone())),
            )
            .child(
                div()
                    .id("native-dialog-body")
                    .mt_4()
                    .max_w(px(360.))
                    // A very long passage must not push the actions past the
                    // window edge; it scrolls within this cap.
                    .max_h(px(120.))
                    .overflow_y_scroll()
                    .text_size(px(15.))
                    .line_height(px(24.))
                    .text_color(gpui::rgb(ui::theme::text_secondary()))
                    .child(gpui::text!(self.body.clone())),
            )
            .child(div().flex_1())
            .child(actions)
            .into_any_element()
    }
}

/// Open a [`NativeDialog`] in its own window and hand back its answer.
fn show_native_dialog(
    headline: gpui::SharedString,
    body: gpui::SharedString,
    buttons: Vec<NativeDialogButton>,
    height: f32,
    cx: &mut App,
) -> tokio::sync::oneshot::Receiver<usize> {
    show_native_dialog_with_default(headline, body, buttons, 0, height, cx)
}

fn show_native_dialog_with_default(
    headline: gpui::SharedString,
    body: gpui::SharedString,
    buttons: Vec<NativeDialogButton>,
    default_index: usize,
    height: f32,
    cx: &mut App,
) -> tokio::sync::oneshot::Receiver<usize> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let bounds = Bounds::centered(
        None,
        size(px(520.), px(height + OPAQUE_TITLEBAR_HEIGHT)),
        cx,
    );
    let open = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // X11 WM_CLASS and Wayland app_id must match the packaged
            // desktop entry so this dialog groups with Maple's windows.
            app_id: Some(crate::profile::BUNDLE_ID.to_string()),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(crate::profile::DISPLAY_NAME.into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        move |window, cx| {
            let dialog = NativeDialog::view_with_default(
                headline,
                body,
                buttons,
                default_index,
                Some(sender),
                window,
                cx,
            );
            // A dialog can be the only window left open.
            window
                .observe_window_appearance(|_window, cx| cx.refresh_windows())
                .detach();
            let closing = dialog.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                // Closing answers nothing, as dismissing the OS alert did.
                let _ = closing.update(cx, |dialog, cx| {
                    if !dialog.closed {
                        dialog.closed = true;
                        set_native_dialogs_open(-1, cx);
                    }
                });
                true
            });
            dialog
        },
    );
    cx.spawn(async move |cx| {
        let opened = open.await;
        cx.update(|cx| match opened {
            Ok(_) => {
                set_native_dialogs_open(1, cx);
                cx.activate(true);
            }
            Err(error) => {
                log::error!("Could not show a native dialog: {error}");
            }
        });
    })
    .detach();
    receiver
}

/// Debug builds (never tests, never release) open one dialog fixture
/// shortly after launch when MAPLE_DEBUG_NATIVE_DIALOG is set, so states a
/// live run cannot reach on demand — a save failure, a ready update — can be
/// captured.
fn native_dialog_fixture() -> Option<String> {
    if cfg!(debug_assertions) && !cfg!(test) {
        std::env::var("MAPLE_DEBUG_NATIVE_DIALOG").ok()
    } else {
        None
    }
}

fn show_native_dialog_fixture(kind: &str, cx: &mut App) {
    let (headline, body, buttons): (
        gpui::SharedString,
        gpui::SharedString,
        Vec<NativeDialogButton>,
    ) = match kind {
        "attention" => (
            tr("native-store-attention"),
            tr("native-save-failed-open"),
            vec![NativeDialogButton::accent(
                "native-attention-ok",
                tr("native-ok"),
            )],
        ),
        "attention-retry" => (
            tr("native-save-failed"),
            tr("native-save-failed-open"),
            vec![
                NativeDialogButton::calm(
                    "native-attention-keep-viewing",
                    tr("native-keep-viewing"),
                ),
                NativeDialogButton::accent(
                    "native-attention-retry-saving",
                    tr("native-retry-saving"),
                ),
            ],
        ),
        "about" => (
            crate::profile::DISPLAY_NAME.into(),
            tr_args(
                "native-about-details",
                [
                    ("version", TitleBar::version().into()),
                    (
                        "status",
                        ui::settings::presentation::update_label(
                            &crate::update::Snapshot::initial(),
                            &ui::i18n::MessageCache::default(),
                        )
                        .into(),
                    ),
                ],
            ),
            vec![NativeDialogButton::accent(
                "native-about-ok",
                tr("native-ok"),
            )],
        ),
        "update" => (
            tr_args(
                "update-confirmation-title-version",
                [("version", "0.0.25".into())],
            ),
            tr("update-confirmation-detail"),
            vec![
                NativeDialogButton::calm(
                    "update-confirmation-later",
                    tr("update-confirmation-later"),
                ),
                NativeDialogButton::accent(
                    "update-confirmation-restart",
                    tr("update-confirmation-restart"),
                ),
            ],
        ),
        "no-tray" => (
            tr("native-keep-open-title"),
            tr("native-no-tray"),
            vec![
                NativeDialogButton::calm("native-keep-open-keep", tr("native-keep-open")),
                NativeDialogButton::accent("native-keep-open-quit", tr("native-quit-maple")),
            ],
        ),
        _ => return,
    };
    drop(show_native_dialog(headline, body, buttons, 300., cx));
}

/// Draw gpui's frame-time overlay over `window` when `MAPLE_FRAME_STATS` is
/// set: `full` for the detailed panel, any other value for frame time
/// alone. A developer aid for judging what a change costs per frame; it
/// paints straight into the scene, so showing it asks for no extra frames.
fn show_frame_stats(window: &mut Window) {
    let mode = match std::env::var("MAPLE_FRAME_STATS").as_deref() {
        Err(_) | Ok("" | "0") => return,
        Ok("full") => gpui::DebugFrameOverlayMode::Full,
        Ok(_) => gpui::DebugFrameOverlayMode::Minimal,
    };
    window.set_debug_frame_overlay_mode(mode);
}

struct QuitPrompt {
    kind: QuitPromptKind,
    messages: ui::i18n::MessageCache,
}
impl QuitPrompt {
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        set_quit_prompt_open(false, cx);
        window.remove_window();
    }
    fn presentation(&self) -> (gpui::SharedString, gpui::SharedString, bool) {
        match &self.kind {
            QuitPromptKind::Confirm(activity) => (
                tr("native-stop-title"),
                quit_activity_body(activity, &self.messages),
                false,
            ),
            QuitPromptKind::Failed(message) => (tr("native-still-open"), message.resolve(), true),
            QuitPromptKind::UnknownActivity => (
                tr("native-quit-unknown-title"),
                tr("native-unknown-activity"),
                false,
            ),
        }
    }
}
impl Render for QuitPrompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        ui::theme::sync_window(window, cx);
        // The prompt: an Array headline, one calm sentence about the live
        // work, and a quiet Keep open beside the single accent Quit pill.
        // The window sets its own body font: nothing else in this OS window
        // inherits MapleApp's root style, and the platform default's metrics
        // differ on Linux.
        let (headline, body, retry) = self.presentation();
        let kind = self.kind.clone();
        div()
            .id("quit-prompt")
            .role(gpui::Role::Dialog)
            .aria_label(headline.clone())
            .size_full()
            .flex()
            .flex_col()
            .px(px(36.))
            .pt(px(20.))
            .pb(px(28.))
            .bg(gpui::rgb(ui::theme::bg_elevated()))
            .font_family(crate::assets::FONT_BODY)
            .text_color(gpui::rgb(ui::theme::text_primary()))
            .child(
                div()
                    .font_family(crate::assets::FONT_DISPLAY)
                    .text_size(px(40.))
                    .line_height(px(42.))
                    .text_color(gpui::rgb(ui::theme::text_heading()))
                    .child(gpui::text!(headline)),
            )
            .child(
                div()
                    .mt_4()
                    .max_w(px(360.))
                    .text_size(px(15.))
                    .line_height(px(24.))
                    .text_color(gpui::rgb(ui::theme::text_secondary()))
                    .child(gpui::text!(body)),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::widgets::ghost_button("keep-maple-open")
                            .debug_selector(|| "keep-maple-open".to_string())
                            .child(gpui::text!(tr("native-keep-open")))
                            .on_click(cx.listener(move |prompt, _, window, cx| {
                                cancel_quit(cx);
                                prompt.close(window, cx);
                                reopen_quit_prompt_after_close(kind.clone(), cx);
                            })),
                    )
                    .child(
                        ui::widgets::primary_button("retry-maple-quit")
                            .debug_selector(|| "retry-maple-quit".to_string())
                            .child(gpui::text!(tr(if retry {
                                "native-retry-quit"
                            } else {
                                "native-quit-maple"
                            })))
                            .on_click(cx.listener(move |prompt, _, window, cx| {
                                prompt.close(window, cx);
                                if retry {
                                    quit_app(cx);
                                } else if let Some(state) =
                                    cx.try_global::<DesktopLifecycle>().cloned()
                                {
                                    drain_and_quit(state, cx);
                                }
                            })),
                    ),
            )
            .into_any_element()
    }
}

/// Check current host mode rather than a possibly stale event flag. Closing
/// immediately after setting a password must hide the window, keeping its key
/// owner resident, even before a polling update reaches the GUI.
pub(crate) fn close_window(window: &mut Window, cx: &mut App) {
    let Some(state) = cx.try_global::<DesktopLifecycle>().cloned() else {
        finish_quit(cx);
        return;
    };
    if state.updater.restart_path().is_some() {
        quit_app(cx);
        return;
    }
    if !may_finish_quit(cx) {
        show_update_about(cx);
        return;
    }
    if state.closing.replace(true) {
        return;
    }
    if state.backend.store_state() == maple_agent::store::StoreState::Open {
        persist_window_state();
    }
    let backend = state.backend.clone();
    let query = backend.clone().spawn(async move {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            backend.local_control::<DesktopStoreStatus>("store_status", ()),
        )
        .await
        .map_err(|_| "The host did not answer its store status check".to_string())?
    });
    window
        .spawn(cx, async move |cx| {
            let result = query.await;
            let resident = match result {
                Ok(Ok(status)) => {
                    state.store_resident.store(
                        status.keeps_resident(),
                        std::sync::atomic::Ordering::Release,
                    );
                    // Make the tray visible before removing the last window,
                    // including a close immediately after password setup.
                    let _ = cx.update(|window, cx| {
                        if let Some(Some(root)) = window.root::<MapleApp>() {
                            root.update(cx, |app, cx| {
                                app.apply_store_completion_notice(&status, cx);
                                app.update_tray();
                            });
                        }
                    });
                    state
                        .store_resident
                        .load(std::sync::atomic::Ordering::Acquire)
                        || state
                            .remote_enabled
                            .load(std::sync::atomic::Ordering::Acquire)
                }
                result => {
                    state.closing.set(false);
                    log::warn!("Could not check Maple host before closing window: {result:?}");
                    let _ = cx.update(|_, cx| {
                        show_quit_warning(UiText::key("native-close-state-failed"), cx)
                    });
                    return;
                }
            };
            if !resident {
                let _ = cx.update(|_, cx| detach_and_close(state, cx));
                return;
            }
            #[cfg(target_os = "macos")]
            {
                state.closing.set(false);
                let _ = cx.update(|_, cx| cx.hide());
            }
            #[cfg(not(target_os = "macos"))]
            {
                let can_background = state.can_background;
                let check = state.backend.spawn(async move {
                    #[cfg(target_os = "linux")]
                    {
                        can_background && crate::tray::usable().await
                    }
                    #[cfg(target_os = "windows")]
                    {
                        can_background
                    }
                });
                let usable = check.await.unwrap_or(false);
                state.closing.set(false);
                let prompt = cx
                    .update(|window, cx| {
                        if usable {
                            window.remove_window();
                            None
                        } else {
                            Some(show_native_dialog(
                                tr("native-keep-open-title"),
                                tr("native-no-tray"),
                                vec![
                                    NativeDialogButton::calm(
                                        "native-keep-open-keep",
                                        tr("native-keep-open"),
                                    ),
                                    NativeDialogButton::accent(
                                        "native-keep-open-quit",
                                        tr("native-quit-maple"),
                                    ),
                                ],
                                300.,
                                cx,
                            ))
                        }
                    })
                    .ok()
                    .flatten();
                if let Some(prompt) = prompt
                    && prompt.await == Ok(1)
                {
                    let _ = cx.update(|_, cx| quit_app(cx));
                }
            }
        })
        .detach();
}

/// What a main window installs, whether it opens at launch or from the tray.
fn install_main_window_behavior(
    window: &mut Window,
    cx: &mut App,
    remote_enabled: Arc<std::sync::atomic::AtomicBool>,
    can_background: bool,
) {
    if cx.has_global::<DesktopLifecycle>() {
        let state = cx.global_mut::<DesktopLifecycle>();
        state.remote_enabled = remote_enabled;
        state.can_background = can_background;
    }
    window.on_window_should_close(cx, |window, cx| {
        close_window(window, cx);
        false
    });
    // A system theme change must reach every view.
    window
        .observe_window_appearance(|_window, cx| cx.refresh_windows())
        .detach();
}

/// Shown only if a paint happens before `run` picks the first screen,
/// which places it in the same event-loop turn as the window open.
fn restoring_view() -> gpui::Div {
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .flex()
        .justify_center()
        .items_center()
        .bg(gpui::rgb(ui::theme::bg_app()))
        .child(ui::titlebar::drag_strip())
        .child(
            div()
                .text_sm()
                .text_color(gpui::rgb(ui::theme::text_secondary()))
                .child(tr("native-signing-in")),
        )
}

/// Last seen window geometry, read back when the app quits.
static WINDOW_STATE: std::sync::Mutex<Option<crate::settings::WindowState>> =
    std::sync::Mutex::new(None);

/// The UUID of the display the window was last seen on. Render runs every
/// frame, so the platform lookup only reruns when the display changes.
static WINDOW_DISPLAY: std::sync::Mutex<Option<(gpui::DisplayId, Option<String>)>> =
    std::sync::Mutex::new(None);

/// Runs on every root render, which includes every move, resize and maximize.
fn remember_window_state(window: &Window, cx: &App) {
    let bounds = window.window_bounds();
    let Some(mut state) = window_state_for(bounds) else {
        return;
    };
    let origin = bounds.get_bounds().origin;
    state.position = window.display(cx).and_then(|display| {
        let id = display.id();
        let mut cached = WINDOW_DISPLAY.lock().ok()?;
        if cached.as_ref().is_none_or(|(seen, _)| *seen != id) {
            *cached = Some((id, display.uuid().ok().map(|uuid| uuid.to_string())));
        }
        Some(crate::settings::WindowPosition {
            x: f32::from(origin.x),
            y: f32::from(origin.y),
            display: cached.as_ref()?.1.clone()?,
        })
    });
    if let Ok(mut slot) = WINDOW_STATE.lock() {
        *slot = Some(state);
    }
}

/// Opening bounds for the main window: the saved size and position, or a
/// centered default. Position applies only while its display is attached.
fn main_window_placement(
    saved: Option<crate::settings::WindowState>,
    cx: &App,
) -> (WindowBounds, Option<gpui::DisplayId>) {
    let saved = saved.map(crate::settings::WindowState::clamped);
    let window_size = saved
        .as_ref()
        .map(|state| size(px(state.width), px(state.height)))
        .unwrap_or_else(|| size(px(1280.), px(860.)));
    let placed = saved.as_ref().and_then(|state| {
        let position = state.position.as_ref()?;
        let display = saved_display(position, cx)?;
        Some((
            Bounds::new(point(px(position.x), px(position.y)), window_size),
            display.id(),
        ))
    });
    let (bounds, display) = match placed {
        Some((bounds, display)) => (bounds, Some(display)),
        None => (Bounds::centered(None, window_size, cx), None),
    };
    let bounds = if saved.is_some_and(|state| state.maximized) {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    };
    (bounds, display)
}

fn saved_display(
    position: &crate::settings::WindowPosition,
    cx: &App,
) -> Option<std::rc::Rc<dyn gpui::PlatformDisplay>> {
    cx.displays().into_iter().find(|display| {
        display
            .uuid()
            .is_ok_and(|uuid| uuid.to_string() == position.display)
    })
}

/// The state worth saving for `bounds`. Fullscreen yields `None`: its
/// bounds are the monitor, and saving them as "maximized" made the next
/// launch open maximized instead of at the last windowed size.
fn window_state_for(bounds: WindowBounds) -> Option<crate::settings::WindowState> {
    let (bounds, maximized) = match bounds {
        WindowBounds::Windowed(bounds) => (bounds, false),
        WindowBounds::Maximized(bounds) => (bounds, true),
        WindowBounds::Fullscreen(_) => return None,
    };
    Some(crate::settings::WindowState {
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
        maximized,
        position: None,
    })
}

/// Queue the last seen window state for the host-owned settings store.
fn persist_window_state() {
    let state = WINDOW_STATE.lock().ok().and_then(|slot| slot.clone());
    if let Some(state) = state {
        crate::settings::save_window_state(state);
    }
}

/// Every key binding the window uses. Tests register the same set, so
/// what they exercise is what ships.
#[cfg(test)]
pub(crate) fn register_key_bindings(cx: &mut App) {
    crate::keymap::bootstrap(cx);
}

fn main_window_options(
    (window_bounds, display_id): (WindowBounds, Option<gpui::DisplayId>),
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(window_bounds),
        display_id,
        // X11 WM_CLASS and Wayland app_id must match the packaged desktop
        // entry, so Dev, Prod, Research, and local debug windows group apart.
        app_id: Some(crate::profile::BUNDLE_ID.to_string()),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some(ui::titlebar::WINDOW_TITLE.into()),
            appears_transparent: ui::titlebar::TRANSPARENT_TITLEBAR,
            traffic_light_position: ui::titlebar::TRANSPARENT_TITLEBAR
                .then_some(ui::titlebar::TRAFFIC_LIGHT_POSITION),
        }),
        app_owns_titlebar_drag: ui::titlebar::TRANSPARENT_TITLEBAR,
        ..Default::default()
    }
}

struct StartupError {
    /// The original diagnostic. It stays on screen and in copied details
    /// after `localized_message` replaces it as the window's status.
    message: String,
    localized_message: Option<UiText>,
    stopping: bool,
    retry_backend: Option<Arc<AgentBackend>>,
    requires_completed_stop: bool,
    /// Whether the one-shot growth for a status has already fired.
    grown_for_status: bool,
    diagnostics: crate::diagnostics::DiagnosticInfo,
    details_copied: bool,
}

#[cfg(test)]
use crate::diagnostics::home_relative_path;

/// A native-hook startup failure must keep its newly owned host's stop proof
/// as the authority for Close and application Quit, independent of residency.
#[cfg(target_os = "macos")]
#[derive(Clone)]
struct GuardedStartupFailure(Entity<StartupError>);

/// The one-shot growth when a status first replaces the failure: only the
/// status stack needs the taller window, the growth must fire exactly once
/// when that status appears, and it must never fight the WM or a later user
/// resize. The width is preserved so a user's widen survives.
fn startup_error_status_target(
    bounds: Size<Pixels>,
    has_status: bool,
    handled: &mut bool,
) -> Option<Size<Pixels>> {
    if !has_status || *handled {
        return None;
    }
    // Consume the first status even if the window is already tall enough.
    // A later user resize must not turn it into a fresh growth request.
    *handled = true;
    if bounds.height >= px(480.) {
        return None;
    }
    Some(size(bounds.width, px(480.)))
}

#[cfg(target_os = "macos")]
impl gpui::Global for GuardedStartupFailure {}

impl StartupError {
    fn new(message: String) -> Self {
        Self {
            message,
            localized_message: None,
            stopping: false,
            retry_backend: None,
            requires_completed_stop: false,
            grown_for_status: false,
            diagnostics: crate::diagnostics::DiagnosticInfo::for_current_profile(),
            details_copied: false,
        }
    }

    #[cfg(target_os = "macos")]
    fn requiring_host_stop(message: String, backend: Arc<AgentBackend>) -> Self {
        Self {
            retry_backend: Some(backend),
            requires_completed_stop: true,
            ..Self::new(message)
        }
    }

    /// Plain text for a support reply. Labels stay English for support;
    /// the status is whatever the window currently shows.
    fn details_report(&self) -> String {
        let status = self.localized_message.as_ref().map(UiText::resolve);
        crate::diagnostics::support_details_report(
            &self.diagnostics,
            Some((&self.message, status.as_deref())),
        )
    }

    fn copy_details(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(self.details_report()));
        self.details_copied = true;
        cx.notify();
    }

    fn show_log(&mut self, cx: &mut Context<Self>) {
        reveal_diagnostic_log_for(
            self.diagnostics.store_paths.clone(),
            self.diagnostics.log_display.clone(),
            cx,
        );
    }

    fn request_close(&mut self, cx: &mut Context<Self>) {
        if !self.close_is_allowed() {
            self.retry_required_stop(true, cx);
        } else {
            cx.quit();
        }
    }

    fn close_is_allowed(&self) -> bool {
        !self.requires_completed_stop
    }

    fn finish_required_stop(&mut self, result: Result<(), String>) -> bool {
        self.stopping = false;
        match result {
            Ok(()) => {
                self.requires_completed_stop = false;
                self.retry_backend = None;
                self.localized_message = Some(UiText::key("native-stop-complete"));
                true
            }
            Err(error) => {
                self.localized_message = Some(UiText::message(
                    "native-stop-failed",
                    [("error", error.into())],
                ));
                false
            }
        }
    }

    fn retry_required_stop(&mut self, quit_when_stopped: bool, cx: &mut Context<Self>) {
        if !self.requires_completed_stop || self.stopping {
            return;
        }
        let Some(backend) = self.retry_backend.clone() else {
            // Losing the retry handle is not evidence that the owner lock was
            // released. Keep the window and its completed-stop guard intact.
            self.localized_message = Some(UiText::key("native-stop-unavailable"));
            cx.notify();
            return;
        };
        self.stopping = true;
        // A fresh attempt must not keep the previous failure on screen.
        self.localized_message = None;
        cx.notify();
        let stop_backend = backend.clone();
        let stop =
            backend.spawn(async move { crate::host::request_stop(stop_backend.api_url()).await });
        cx.spawn(async move |this, cx| {
            let result = stop
                .await
                .unwrap_or_else(|_| Err("The host stop request did not finish".into()));
            let _ = this.update(cx, |this, cx| {
                if this.finish_required_stop(result) {
                    if let Some(state) = cx.try_global::<DesktopLifecycle>() {
                        state.quit_completed.set(true);
                    }
                    if quit_when_stopped {
                        cx.quit();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn stop_old_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stopping {
            return;
        }
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &tr("native-stop-existing-title"),
            Some(&tr("native-stop-existing-detail")),
            &[
                gpui::PromptButton::Cancel(tr("native-cancel")),
                gpui::PromptButton::Other(tr("native-stop-reopen")),
            ],
            cx,
        );
        // A fresh attempt must not keep the previous failure on screen.
        self.localized_message = None;
        cx.notify();
        self.stopping = true;
        cx.spawn(async move |this, cx| {
            let result = if answer.await == Ok(1) {
                Some(
                    cx.background_executor()
                        .spawn(async move {
                            crate::host::stop(&crate::configured_api_url())?;
                            crate::self_launch::command()?
                                .spawn()
                                .map_err(|e| e.to_string())?;
                            Ok::<(), String>(())
                        })
                        .await,
                )
            } else {
                None
            };
            let _ = this.update(cx, |this, cx| {
                this.stopping = false;
                match result {
                    Some(Ok(())) => finish_quit(cx),
                    Some(Err(error)) => {
                        this.localized_message = Some(UiText::message(
                            "native-restart-failed",
                            [("error", error.into())],
                        ))
                    }
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for StartupError {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // This window never renders MapleApp, which is where the palette
        // otherwise resolves; follow the OS appearance here, every frame.
        ui::theme::sync_window(window, cx);
        // A status that replaces the failure adds its own sentence and a
        // details pane; the failure-only window is sized for neither.
        // Grow once, when the status first appears, and never again: the
        // guarded 520px window already fits the larger stack, and a
        // re-checked rule would fight a tiling WM or a user resize.
        if let Some(target) = startup_error_status_target(
            window.bounds().size,
            self.localized_message.is_some(),
            &mut self.grown_for_status,
        ) {
            window.resize(target);
        }
        // The startup failure in the Quit prompt's language: a display
        // headline, the failure as one plain passage, quiet evidence
        // (details, log path), and one accent recovery pill beside a
        // quiet Close. The window sets its own body font: nothing else
        // in this OS window inherits MapleApp's root style, and the
        // platform default's metrics differ on Linux.
        let incompatible = !self.requires_completed_stop
            && self.message.contains("Incompatible Maple host or profile");
        let recovery = incompatible || self.requires_completed_stop;
        let close_allowed = self.close_is_allowed();
        div()
            .id("startup-error")
            .role(gpui::Role::Dialog)
            .aria_label(tr("native-startup-title"))
            .size_full()
            .flex()
            .flex_col()
            .px(px(36.))
            .pt(px(20.))
            .pb(px(28.))
            .bg(gpui::rgb(ui::theme::bg_elevated()))
            .font_family(crate::assets::FONT_BODY)
            .text_color(gpui::rgb(ui::theme::text_primary()))
            .child(
                div()
                    .font_family(crate::assets::FONT_DISPLAY)
                    .text_size(px(40.))
                    .line_height(px(42.))
                    .text_color(gpui::rgb(ui::theme::text_heading()))
                    .child(gpui::text!(tr("native-startup-title"))),
            )
            .child(
                div()
                    .id("startup-error-passage")
                    .mt_4()
                    .max_w(px(480.))
                    // A very long raw diagnostic must not push the actions
                    // past the window edge; it scrolls within this cap.
                    .max_h(px(120.))
                    .overflow_y_scroll()
                    .text_size(px(15.))
                    .line_height(px(24.))
                    .text_color(gpui::rgb(ui::theme::text_secondary()))
                    .child(gpui::text!(
                        self.localized_message
                            .as_ref()
                            .map(UiText::resolve)
                            .unwrap_or_else(|| self.message.clone().into())
                    )),
            )
            // A guarded start must stay open until the host stop is
            // proven; the wait sentence sits with the failure, and a
            // status that replaces the failure already carries its own
            // keep-open instruction.
            .when(
                self.requires_completed_stop && self.localized_message.is_none(),
                |view| {
                    view.child(
                        div()
                            .mt_2()
                            .max_w(px(480.))
                            .text_size(px(15.))
                            .line_height(px(24.))
                            .text_color(gpui::rgb(ui::theme::text_secondary()))
                            .child(gpui::text!(tr("native-wait-stop"))),
                    )
                },
            )
            // Once a status replaces the original error, keep the error as
            // details: it is the only evidence of why startup failed.
            .when(self.localized_message.is_some(), |view| {
                view.child(
                    div()
                        .mt_3()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_sm()
                        .child(
                            div()
                                .text_color(gpui::rgb(ui::theme::text_secondary()))
                                .child(gpui::text!(tr("native-startup-details"))),
                        )
                        .child(
                            div()
                                .id("startup-error-details")
                                .max_h(px(88.))
                                .overflow_y_scroll()
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .bg(gpui::rgb(ui::theme::bg_app()))
                                .child(gpui::text!(self.message.clone())),
                        ),
                )
            })
            .child(
                div()
                    .mt_4()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_sm()
                    .child(
                        div()
                            .text_color(gpui::rgb(ui::theme::text_secondary()))
                            .child(gpui::text!(tr("native-startup-log-file"))),
                    )
                    .child(gpui::text!(self.diagnostics.log_display.clone())),
            )
            .child(
                div()
                    .mt_4()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        ui::widgets::ghost_button("copy-startup-details")
                            .child(gpui::text!(if self.details_copied {
                                tr("native-startup-details-copied")
                            } else {
                                tr("native-startup-copy-details")
                            }))
                            .on_click(cx.listener(|this, _, _, cx| this.copy_details(cx))),
                    )
                    .child(
                        ui::widgets::ghost_button("show-startup-log")
                            .child(gpui::text!(tr("native-startup-show-log")))
                            .on_click(cx.listener(|this, _, _, cx| this.show_log(cx))),
                    ),
            )
            .child(div().flex_1())
            .child(
                div()
                    .mt_4()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .when(close_allowed && recovery, |row| {
                        row.child(
                            ui::widgets::ghost_button("close-startup-error")
                                .child(gpui::text!(tr("native-close")))
                                .on_click(cx.listener(|this, _, _, cx| this.request_close(cx))),
                        )
                    })
                    .when(incompatible, |row| {
                        row.child(
                            ui::widgets::primary_button("stop-incompatible-host")
                                .child(gpui::text!(if self.stopping {
                                    tr("native-stopping")
                                } else {
                                    tr("native-stop-existing")
                                }))
                                .when(self.stopping, |button| button.opacity(0.5))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.stop_old_host(window, cx)
                                })),
                        )
                    })
                    .when(self.requires_completed_stop, |row| {
                        row.child(
                            ui::widgets::primary_button("retry-startup-host-stop")
                                .child(gpui::text!(if self.stopping {
                                    tr("native-stopping-host")
                                } else {
                                    tr("native-retry-stop")
                                }))
                                .when(self.stopping, |button| button.opacity(0.5))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.retry_required_stop(false, cx)
                                })),
                        )
                    })
                    // With no recovery to offer, Close is the one accent action.
                    .when(close_allowed && !recovery, |row| {
                        row.child(
                            ui::widgets::primary_button("close-startup-error")
                                .child(gpui::text!(tr("native-close")))
                                .on_click(cx.listener(|this, _, _, cx| this.request_close(cx))),
                        )
                    }),
            )
    }
}

/// Both startup paths build GPUI windows outside any bundle context:
/// the standalone error window renders the same display and body fonts
/// as the main app, so font registration is shared, not repeated.
fn register_bundled_fonts(cx: &mut App) {
    if let Err(error) = cx.text_system().add_fonts(
        crate::assets::FONTS
            .iter()
            .map(|bytes| std::borrow::Cow::Borrowed(*bytes))
            .collect(),
    ) {
        log::warn!("failed to register bundled fonts: {error}");
    }
}

/// Deterministic geometry fixtures for the startup-failure states a live
/// start cannot reach on demand: the guarded stop and the restart-failure
/// status. `MAPLE_DEBUG_STARTUP_ERROR=incompatible|guarded|restart`,
/// optionally suffixed with a locale, as in `guarded-de`.
fn fixture_startup_error(state: &str, error: String) -> StartupError {
    match state {
        "guarded" => {
            let mut startup = StartupError::new(
                "Maple's termination coordinator requires the main thread; the \
                 native application delegate is FixtureDelegate, not derived from \
                 the reviewed GPUIApplicationDelegate"
                    .into(),
            );
            startup.requires_completed_stop = true;
            // The worst stack: a failed retry has replaced the failure with
            // a status, keeping the original error as details.
            startup.localized_message = Some(UiText::message(
                "native-stop-failed",
                [(
                    "error",
                    "the fixture host did not release its ownership lock".into(),
                )],
            ));
            startup
        }
        "restart" => {
            let mut startup = StartupError::new(
                "Incompatible Maple host or profile. Close the existing host or \
                 run `maple-agent host stop` for this profile, then reopen Maple."
                    .into(),
            );
            startup.localized_message = Some(UiText::message(
                "native-restart-failed",
                [("error", "the fixture exit status was FixtureStatus".into())],
            ));
            startup
        }
        "incompatible" => StartupError::new(
            "Incompatible Maple host or profile. Close the existing host or run \
             `maple-agent host stop` for this profile, then reopen Maple."
                .into(),
        ),
        _ => StartupError::new(error),
    }
}

fn show_startup_error(error: String) {
    #[cfg(target_os = "linux")]
    let restart_path = crate::self_launch::executable().ok();
    // The failure window follows the resolved preferences: the guarded
    // variant picks up hydrated settings, and the standalone window falls
    // back to the OS appearance and system locale rather than opening a
    // store that a locked or older host may own.
    let settings = crate::settings::load_settings();
    // Debug-only geometry fixtures; a no-op in release builds and tests,
    // like the Quit prompt's debug loop.
    let (fixture_state, fixture_locale) = if cfg!(debug_assertions)
        && !cfg!(test)
        && std::env::var_os("MAPLE_DEBUG_STARTUP_ERROR").is_some()
    {
        match std::env::var("MAPLE_DEBUG_STARTUP_ERROR")
            .unwrap_or_default()
            .split_once('-')
        {
            Some((state, locale)) => (state.to_string(), Some(locale.to_string())),
            None => (
                std::env::var("MAPLE_DEBUG_STARTUP_ERROR").unwrap_or_default(),
                None,
            ),
        }
    } else {
        Default::default()
    };
    gpui_platform::application().run(move |cx| {
        cx.set_app_identity(crate::profile::BUNDLE_ID, crate::profile::DISPLAY_NAME);
        register_bundled_fonts(cx);
        ui::i18n::initialize_saved_preference(
            fixture_locale.as_deref().or(settings.locale.as_deref()),
        );
        ui::theme::apply_preference(ui::theme::Preference::parse(&settings.theme), cx);
        #[cfg(target_os = "linux")]
        if let Some(path) = restart_path {
            cx.set_restart_path(path);
        }
        cx.on_action(|_: &QuitApp, cx| quit_app(cx));
        cx.on_action(|_: &crate::diagnostics::ShowDiagnosticLog, cx| cx.defer(show_diagnostic_log));
        ui::menus::install(cx);
        let bounds = if fixture_state == "guarded" {
            Bounds::centered(None, size(px(640.), px(520. + OPAQUE_TITLEBAR_HEIGHT)), cx)
        } else {
            Bounds::centered(None, size(px(600.), px(440. + OPAQUE_TITLEBAR_HEIGHT)), cx)
        };
        let open = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                app_id: Some(crate::profile::BUNDLE_ID.into()),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(crate::profile::DISPLAY_NAME.into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                window.on_window_should_close(cx, |_, cx| {
                    finish_quit(cx);
                    true
                });
                // The window follows the OS appearance; redraw when it
                // changes while the window is open.
                window
                    .observe_window_appearance(|_window, cx| cx.refresh_windows())
                    .detach();
                cx.new(|_| fixture_startup_error(&fixture_state, error))
            },
        );
        cx.spawn(async move |cx| {
            let result = open.await;
            cx.update(|cx| {
                if let Err(error) = result {
                    log::error!("Could not show the startup error: {error}");
                    finish_quit(cx);
                } else {
                    cx.activate(true);
                }
            });
        })
        .detach();
    });
}

fn spawn_update_subscription(
    root: Entity<MapleApp>,
    mut update_events: tokio::sync::watch::Receiver<crate::update::Snapshot>,
    cx: &mut App,
) {
    let root = root.downgrade();
    cx.spawn(async move |cx| {
        while update_events.changed().await.is_ok() {
            let snapshot = update_events.borrow_and_update().clone();
            if root
                .update(cx, |app, cx| app.set_update(snapshot, cx))
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

fn dispatch_update_action(action: crate::update::UpdateAction, cx: &mut App) {
    for window in cx.windows() {
        let _ = window.update(cx, |root, _window, cx| {
            if let Ok(app) = root.downcast::<MapleApp>() {
                app.update(cx, |app, cx| app.update_action(action, cx));
            }
        });
    }
}

fn show_update_about(cx: &mut App) {
    for window in cx.windows() {
        let _ = window.update(cx, |root, window, cx| {
            if let Ok(app) = root.downcast::<MapleApp>() {
                window.activate_window();
                app.update(cx, |app, cx| app.show_about(window, cx));
            }
        });
    }
}

fn show_diagnostic_log(cx: &mut App) {
    let (store_paths, log_display) = crate::diagnostics::log_display_for_current_profile();
    reveal_diagnostic_log_for(store_paths, log_display, cx);
}

fn reveal_diagnostic_log_for(
    store_paths: maple_agent::store::StorePaths,
    log_display: String,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        let target = cx
            .background_executor()
            .spawn(async move { crate::diagnostics::reveal_log_target(&store_paths) })
            .await;
        cx.update(|cx| {
            if let Some(path) = target {
                cx.reveal_path(&path);
            } else {
                drop(show_native_dialog(
                    tr("native-diagnostic-log-missing-title"),
                    tr_args(
                        "native-diagnostic-log-missing-body",
                        [("path", log_display.into())],
                    ),
                    vec![NativeDialogButton::accent(
                        "native-diagnostic-log-missing-ok",
                        tr("native-ok"),
                    )],
                    300.,
                    cx,
                ));
            }
        });
    })
    .detach();
}

pub fn run() {
    crate::init_logging(crate::LogOutput::FileAndStderr, "desktop");
    log::debug!("startup: logging ready at {} ms", crate::startup_elapsed());
    #[cfg(target_os = "linux")]
    let restart_path = match crate::self_launch::executable() {
        Ok(path) => path,
        Err(error) => {
            log::error!("Could not start Maple: {error}");
            show_startup_error(error);
            return;
        }
    };

    // The frontend starts with defaults until the host's bounded settings
    // snapshot arrives. Locked startup never reads saved application data.
    let startup_settings = crate::settings::load_settings();
    let backend = match AgentBackend::new(
        crate::configured_api_url(),
        startup_settings.effective_harness_instructions(),
    ) {
        Ok(backend) => Arc::new(backend),
        Err(error) => {
            log::error!("Could not start Maple: {error}");
            show_startup_error(error);
            return;
        }
    };
    log::debug!("startup: backend ready at {} ms", crate::startup_elapsed());

    gpui_platform::application()
        .with_assets(crate::assets::Assets)
        .run(move |cx: &mut App| {
            cx.set_app_identity(crate::profile::BUNDLE_ID, crate::profile::DISPLAY_NAME);
            #[cfg(target_os = "linux")]
            cx.set_restart_path(restart_path);
            cx.set_quit_mode(gpui::QuitMode::Explicit);
            log::debug!("startup: gpui app ready at {} ms", crate::startup_elapsed());
            register_bundled_fonts(cx);
            ui::spell::preload();
            cx.on_action(|_: &QuitApp, cx| quit_app(cx));
            // Menu actions dispatch while the active window is borrowed.
            // Re-enter its view only after the dispatch has unwound.
            cx.on_action(|_: &crate::update::AboutAgent, cx| cx.defer(show_update_about));
            cx.on_action(|_: &crate::diagnostics::ShowDiagnosticLog, cx| {
                cx.defer(show_diagnostic_log)
            });
            cx.on_action(|_: &crate::update::CheckForUpdates, cx| {
                cx.defer(|cx| {
                    show_update_about(cx);
                    dispatch_update_action(crate::update::UpdateAction::Check, cx);
                });
            });
            #[cfg(target_os = "macos")]
            {
                cx.on_action(|_: &Hide, cx| cx.hide());
                cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
                cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
            }
            let shortcut_runtime = crate::shortcuts::ShortcutRuntime::bootstrap(
                &startup_settings.shortcut_overrides,
                cx,
            );
            ui::theme::apply_preference(ui::theme::Preference::parse(&startup_settings.theme), cx);
            #[cfg(target_os = "linux")]
            crate::platform::portal::start(&backend, cx);
            ui::typography::apply(
                ui::typography::ChatFontFamily::parse(&startup_settings.chat_font_family),
                startup_settings.chat_font_size,
            );
            ui::menus::install(cx);
            // A click on a notification brings the app forward and shows
            // the task it was about (tags are `task:<session id>`; see
            // `ChatScreen::notify_desktop`).
            cx.on_system_notification_response(|response, cx| {
                cx.activate(true);
                let session_id = response.tag.strip_prefix("task:").map(str::to_owned);
                let remote_task = response
                    .tag
                    .strip_prefix("remote-task:")
                    .and_then(|tag| tag.split_once(':'))
                    .map(|(host, task)| (host.to_owned(), task.to_owned()));
                for window in cx.windows() {
                    window
                        .update(cx, |root, window, cx| {
                            window.activate_window();
                            if let Ok(app) = root.downcast::<MapleApp>() {
                                app.update(cx, |app, cx| {
                                    if let Some((host, task)) = &remote_task {
                                        app.navigate(
                                            Navigate {
                                                computer: Some(host.clone()),
                                                destination: Destination::Task(task.clone()),
                                            },
                                            cx,
                                        );
                                    } else if let Some(task) = &session_id {
                                        app.navigate(
                                            Navigate {
                                                computer: None,
                                                destination: Destination::Task(task.clone()),
                                            },
                                            cx,
                                        );
                                    }
                                    cx.notify();
                                });
                            }
                        })
                        .ok();
                }
            });
            cx.set_reduce_motion(startup_settings.reduce_motion);
            let window_placement = main_window_placement(startup_settings.window.clone(), cx);
            let updater = crate::update::Controller::new(false);
            let update_events = updater.subscribe();
            let remote_enabled = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let store_resident = Arc::new(std::sync::atomic::AtomicBool::new(false));
            cx.set_global(DesktopLifecycle {
                backend: backend.clone(),
                updater: updater.clone(),
                remote_enabled: remote_enabled.clone(),
                store_resident: store_resident.clone(),
                can_background: false,
                closing: Default::default(),
                quit_completed: Default::default(),
                quit_requested: Default::default(),
                frontend_detached: Default::default(),
                #[cfg(target_os = "windows")]
                update_restart_pending: Default::default(),
            });
            // Recovery for windows that stop painting after a display
            // change (issue 1640); without it the app still works.
            #[cfg(target_os = "macos")]
            if let Err(error) = native_redraw::install(cx) {
                log::warn!("display change redraw is unavailable: {error}");
            }
            #[cfg(target_os = "macos")]
            if let Err(error) = native_quit::install(cx) {
                // This view has no encryption controls and cannot close or
                // take the ordinary Quit path until request_stop proves EOF
                // and owner-lock release. The drain stays off the UI thread.
                log::error!("{error}");
                // The main window hydrates the locale when its settings
                // load; this window never does, so resolve it here.
                ui::i18n::initialize_saved_preference(
                    crate::settings::load_settings().locale.as_deref(),
                );
                let startup = cx.new(|_| StartupError::requiring_host_stop(error, backend.clone()));
                cx.set_global(GuardedStartupFailure(startup.clone()));
                let view = startup.clone();
                let bounds = Bounds::centered(None, size(px(640.), px(520.)), cx);
                let open = cx.open_window(
                    main_window_options((WindowBounds::Windowed(bounds), None)),
                    move |window, cx| {
                        let closing = view.clone();
                        window.on_window_should_close(cx, move |_, cx| {
                            closing.update(cx, |startup, cx| startup.request_close(cx));
                            false
                        });
                        window
                            .observe_window_appearance(|_window, cx| cx.refresh_windows())
                            .detach();
                        view
                    },
                );
                cx.spawn(async move |cx| {
                    let opened = open.await;
                    cx.update(|cx| {
                        let quit_after_stop = opened.is_err();
                        if let Err(error) = opened {
                            log::error!("Could not show the guarded startup error: {error}");
                        }
                        startup.update(cx, |startup, cx| {
                            startup.retry_required_stop(quit_after_stop, cx)
                        });
                        cx.activate(true);
                    });
                })
                .detach();
                return;
            }
            cx.on_app_quit(|cx| {
                // Host-stop Quit and a saved frontend-only detach complete
                // before AppKit/GPUI gets here. This callback is diagnostic
                // only: GPUI allows 200 ms, too little to own either operation.
                let expected = cx.try_global::<DesktopLifecycle>().is_some_and(|state| {
                    state.quit_completed.get() || state.frontend_detached.get()
                });
                let cleanup = cx.try_global::<DesktopLifecycle>().map(|state| {
                    state.updater.shutdown();
                    state.updater.cleanup_on_exit(state.backend.clone())
                });
                async move {
                    if !expected {
                        log::warn!(
                            "Maple frontend terminated outside completed Quit or intentional detach"
                        );
                    }
                    if let Some(cleanup) = cleanup {
                        // Best effort only; durable SQL shutdown was completed
                        // by the coordinator before this 200 ms GPUI callback.
                        // Only the JoinHandle is polled by GPUI; the cleanup's
                        // timer and filesystem work run on the backend runtime.
                        let _ = cleanup.await;
                    }
                }
            })
            .detach();
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            let (tray, tray_events) = match crate::tray::StatusIcon::new() {
                Ok((tray, events)) => (Some(tray), Some(events)),
                Err(error) => {
                    log::warn!("{error}");
                    (None, None)
                }
            };
            let root_enabled = remote_enabled.clone();
            let root_resident = store_resident.clone();
            let root_backend = backend.clone();
            let root_settings = startup_settings.clone();
            let root_updater = updater.clone();
            let open_main = move |cx: &mut App| {
                cx.open_window(
                    main_window_options(window_placement),
                    move |window, cx| {
                        show_frame_stats(window);
                        cx.new(move |cx| MapleApp {
                            backend: root_backend,
                            screen: Screen::Restoring,
                            user_id: None,
                            parked_chat: None,
                            local_chat: None,
                            selected_host: None,
                            remote_computers: Default::default(),
                            remote_inventory_loaded: false,
                            next_connection_attempt: 0,
                            requested_navigation: None,
                            computers_sync_pending: false,
                            remote_enabled: root_enabled,
                            store_resident: root_resident,
                            store_load_epoch: 0,
                            store_state_event: 0,
                            store_ready: false,
                            store_id: None,
                            store_notice: None,
                            store_notice_is_error: false,
                            seen_store_notice_operation: None,
                            inline_password_completion: None,
                            mode_change_notice: None,
                            inline_mode_notice: None,
                            password_settings_refresh_pending: false,
                            password_settings_refreshing: false,
                            persistence_status: maple_agent::store::PersistenceStatus::default(),
                            persistence_retrying: false,
                            #[cfg(feature = "proxy")]
                            local_api_revision: 0,
                            #[cfg(feature = "proxy")]
                            local_api_host_epoch: 0,
                            #[cfg(feature = "proxy")]
                            local_api_refreshing: false,
                            #[cfg(feature = "proxy")]
                            local_api_refresh_again: false,
                            pending_store_attention: Default::default(),
                            store_attention_open: false,
                            restore_window_geometry: true,
                            #[cfg(any(target_os = "linux", target_os = "windows"))]
                            tray,
                            remote_bridges: std::cell::RefCell::new(Vec::new()),
                            bulk_delete: None,
                            next_bulk_delete_id: 0,
                            settings: root_settings,
                            updater: root_updater,
                            restart_prompt_pending: false,
                            shortcuts: shortcut_runtime,
                            titlebar: cx.new(|_| TitleBar::new(ui::titlebar::WINDOW_TITLE)),
                            plan_check: PlanCheck::default(),
                            native_locale: None,
                            native_messages: Default::default(),
                        })
                    },
                )
            };
            // The first frame wears the saved theme if it arrives in time.
            let saved_theme = startup_theme(backend.clone());
            let store = backend.clone();
            cx.spawn(async move |cx| {
                let theme = saved_theme.await.ok().flatten();
                let store_open =
                    move || store.store_state() == maple_agent::store::StoreState::Open;
                let open_main = finish_startup(theme, store_open, open_main, cx).await;
                let window = open_main
                    .await
                    .unwrap_or_else(|error| panic!("{}", main_window_failure(&error)));
                log::debug!("startup: window open at {} ms", crate::startup_elapsed());
                cx.update(|cx| {
                    window
                        .update(cx, |app: &mut MapleApp, _window, cx| {
                            app.show_store_state(backend.store_state(), cx);
                        })
                        .ok();
                    let root = window
                        .update(cx, |app, window, cx| {
                            // The only window: closing it from the window manager
                            // ends the app the same way the title bar button does.
                            #[cfg(target_os = "macos")]
                            let can_background = {
                                let _ = app;
                                true
                            };
                            #[cfg(any(target_os = "linux", target_os = "windows"))]
                            let can_background = app.tray.is_some();
                            install_main_window_behavior(
                                window,
                                cx,
                                remote_enabled.clone(),
                                can_background,
                            );
                            cx.entity()
                        })
                        .expect("root entity");
                    // Poll/checkpoint only after current-store settings bootstrap.
                    // Follow the root entity rather than the initial window handle so
                    // closing to the tray and reopening a window keeps update snapshots flowing.
                    spawn_update_subscription(root.clone(), update_events, cx);

                    if let Some(kind) = native_dialog_fixture() {
                        cx.spawn(async move |cx| {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(600))
                                .await;
                            cx.update(|cx| show_native_dialog_fixture(&kind, cx));
                        })
                        .detach();
                    }

                    // Local status is cheap and does not contact the enrollment
                    // service. This also notices changes made through the CLI.
                    let status_backend = backend.clone();
                    let status_root = root.clone();
                    let remote_updater = updater.clone();
                    let update_bridge = remote_updates::Bridge::default();
                    cx.spawn(async move |cx| {
                        loop {
                            let (account, epoch, owner) = status_root.update(cx, |app, _| {
                                (
                                    app.user_id.clone(),
                                    app.store_load_epoch,
                                    app.local_chat.as_ref().map(Entity::entity_id),
                                )
                            });
                            let backend = status_backend.clone();
                            let expected_account = account.clone();
                            let bridge = update_bridge.clone();
                            let check_updater = remote_updater.clone();
                            let task = status_backend.spawn(async move {
                                tokio::join!(
                                    backend.remote_setting::<crate::remote::manager::Status>(
                                        "remote_status",
                                        ()
                                    ),
                                    backend.local_control::<DesktopStoreStatus>("store_status", ()),
                                    bridge.poll(backend.clone(), expected_account, check_updater),
                                )
                            });
                            if let Ok((remote, store, update_command)) = task.await {
                                status_root.update(cx, |app, cx| {
                                    if let Ok(store) = store {
                                        app.apply_store_completion_notice(&store, cx);
                                        app.set_store_resident(store.keeps_resident(), cx);
                                        if store.state == maple_agent::store::StoreState::Open
                                            && app.password_settings_refresh_pending
                                            && !app.password_settings_refreshing
                                        {
                                            app.refresh_password_settings(cx);
                                        }
                                    }
                                    if let Some(command) = update_command {
                                        app.begin_remote_install(command, cx);
                                    }
                                    let Ok(status) = remote else { return };
                                    if app.user_id == account
                                        && account.is_some()
                                        && app.store_load_epoch == epoch
                                        && app.local_chat.as_ref().map(Entity::entity_id) == owner
                                        && app.store_ready
                                        && app.backend.store_state()
                                            == maple_agent::store::StoreState::Open
                                    {
                                        if let Screen::Settings(settings) = &app.screen {
                                            settings.update(cx, |settings, cx| {
                                                settings.update_remote_status(status.clone(), cx)
                                            });
                                        }
                                        app.update_computers(status, cx);
                                    }
                                });
                            }
                            cx.background_executor()
                                .timer(std::time::Duration::from_secs(5))
                                .await;
                        }
                    })
                    .detach();
                    #[cfg(any(target_os = "linux", target_os = "windows"))]
                    if let Some(mut events) = tray_events {
                        let tray_root = root.clone();
                        let enabled = remote_enabled.clone();
                        cx.spawn(async move |cx| {
                            while let Some(action) = events.recv().await {
                                match action {
                                    crate::tray::Action::Quit => {
                                        cx.update(quit_app);
                                    }
                                    crate::tray::Action::CheckForUpdates => {
                                        cx.update(|cx| {
                                            dispatch_update_action(
                                                crate::update::UpdateAction::Check,
                                                cx,
                                            )
                                        });
                                    }
                                    crate::tray::Action::Open => {
                                        let open = cx.update(|cx| {
                                            if cx.windows().is_empty() {
                                                let root = tray_root.clone();
                                                let enabled = enabled.clone();
                                                let placement = main_window_placement(
                                                    crate::settings::load_settings().window,
                                                    cx,
                                                );
                                                Some(cx.open_window(
                                                    main_window_options(placement),
                                                    move |window, cx| {
                                                        install_main_window_behavior(
                                                            window, cx, enabled, true,
                                                        );
                                                        root
                                                    },
                                                ))
                                            } else {
                                                for window in cx.windows() {
                                                    let _ = window.update(cx, |_, window, _| {
                                                        window.activate_window()
                                                    });
                                                }
                                                None
                                            }
                                        });
                                        if let Some(open) = open {
                                            if let Err(error) = open.await {
                                                log::error!(
                                                    "Could not reopen main window from tray: {error}"
                                                );
                                            } else {
                                                cx.update(|cx| cx.activate(true));
                                            }
                                        }
                                    }
                                }
                            }
                        })
                        .detach();
                    }

                    // The event pump runs once for the whole process and routes events to
                    // whichever screen is active. It exits when the root entity is gone.
                    let (spawn_backend, take_backend) = (backend.clone(), backend.clone());
                    let rx = spawn_backend.spawn(async move { take_backend.take_events().await });
                    cx.spawn(async move |cx| {
                        let Some(mut rx) = rx.await.ok().flatten() else {
                            return;
                        };
                        while let Some(event) = rx.recv().await {
                            // Drain whatever else is queued so a burst of streaming
                            // chunks costs one update and one render, not one each.
                            let mut batch = vec![event];
                            while let Ok(next) = rx.try_recv() {
                                batch.push(next);
                                if batch.len() >= 256 {
                                    break;
                                }
                            }
                            // This gpui's entity update is infallible; the pump ends
                            // with the channel instead.
                            root.update(cx, |app, cx| app.handle_service_events(batch, cx));
                        }
                    })
                    .detach();

                    cx.activate(true);
                });
            })
            .detach();
        });
}

/// The theme of a store that is locked, damaged or not open yet.
fn standard_look() -> ui::theme::Preference {
    ui::theme::Preference::parse(&crate::settings::AppSettings::default().theme)
}

/// How often a startup held back by Quit checks whether the Quit ended.
const STARTUP_QUIT_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// Wears the saved theme if the store is still open, then opens the main
/// window. A Quit started before then holds the window until it is
/// cancelled or fails; the store can lock meanwhile, so it is checked again.
async fn finish_startup<T>(
    theme: Option<String>,
    store_open: impl Fn() -> bool,
    open: impl FnOnce(&mut App) -> T,
    cx: &mut gpui::AsyncApp,
) -> T {
    let worn = cx.update(|cx| {
        let theme = theme.filter(|_| store_open());
        log::debug!(
            "startup: saved theme {} at {} ms",
            if theme.is_some() {
                "applied"
            } else {
                "not available"
            },
            crate::startup_elapsed()
        );
        if let Some(theme) = &theme {
            ui::theme::apply_preference(ui::theme::Preference::parse(theme), cx);
        }
        theme.is_some()
    });
    while cx.update(|cx| {
        cx.try_global::<DesktopLifecycle>()
            .is_some_and(|state| state.closing.get())
    }) {
        cx.background_executor().timer(STARTUP_QUIT_POLL).await;
    }
    cx.update(|cx| {
        if worn && !store_open() {
            ui::theme::apply_preference(standard_look(), cx);
        }
        open(cx)
    })
}

/// How long the main window waits for the saved theme before it opens in
/// the standard one.
const STARTUP_THEME_DEADLINE: std::time::Duration = std::time::Duration::from_millis(400);

/// The saved theme for the first frame: read only while the store is Open,
/// and `None` on an error or after the deadline.
fn startup_theme(backend: Arc<AgentBackend>) -> tokio::task::JoinHandle<Option<String>> {
    let status_backend = backend.clone();
    let settings_backend = backend.clone();
    backend.spawn(async move {
        saved_theme_within(
            STARTUP_THEME_DEADLINE,
            async move {
                status_backend
                    .local_control::<DesktopStoreStatus>("store_status", ())
                    .await
            },
            || async move {
                settings_backend
                    .get_ui_settings()
                    .await
                    .map(|settings| settings.theme)
            },
        )
        .await
    })
}

async fn saved_theme_within<S, F, T>(
    deadline: std::time::Duration,
    status: S,
    settings: F,
) -> Option<String>
where
    S: std::future::Future<Output = Result<DesktopStoreStatus, String>>,
    F: FnOnce() -> T,
    T: std::future::Future<Output = Result<String, String>>,
{
    tokio::time::timeout(deadline, async {
        let status = status.await.ok()?;
        if status.state != maple_agent::store::StoreState::Open {
            return None;
        }
        settings().await.ok()
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod startup_theme_tests {
    use super::*;
    use maple_agent::store::StoreState;
    use std::{cell::Cell, rc::Rc, time::Duration};

    fn status(state: StoreState) -> Result<DesktopStoreStatus, String> {
        let mut status: DesktopStoreStatus = serde_json::from_value(serde_json::json!({
            "state": {"state": "open"},
            "mode": "plain",
            "setup_operation_id": null,
            "store_id": "store",
        }))
        .expect("status fixture");
        status.state = state;
        Ok(status)
    }

    #[tokio::test]
    async fn an_open_store_supplies_its_saved_theme() {
        let theme = saved_theme_within(
            STARTUP_THEME_DEADLINE,
            async { status(StoreState::Open) },
            || async { Ok("dark".to_string()) },
        )
        .await;
        assert_eq!(theme.as_deref(), Some("dark"));
    }

    #[tokio::test]
    async fn a_store_that_is_not_open_is_never_read() {
        for state in [
            StoreState::Locked,
            StoreState::NeedsSetup,
            StoreState::Maintenance,
        ] {
            let theme = saved_theme_within(
                STARTUP_THEME_DEADLINE,
                async { status(state.clone()) },
                || async { panic!("settings read before unlock") },
            )
            .await;
            assert_eq!(theme, None, "{state:?}");
        }
    }

    #[tokio::test]
    async fn host_errors_open_in_the_standard_theme() {
        let theme = saved_theme_within(
            STARTUP_THEME_DEADLINE,
            async { Err("host unavailable".to_string()) },
            || async { Ok("dark".to_string()) },
        )
        .await;
        assert_eq!(theme, None);
        let theme = saved_theme_within(
            STARTUP_THEME_DEADLINE,
            async { status(StoreState::Open) },
            || async { Err("Could not read UI settings".to_string()) },
        )
        .await;
        assert_eq!(theme, None);
    }

    /// A slow host never holds the window past the deadline, whichever
    /// request is slow.
    #[tokio::test(start_paused = true)]
    async fn a_slow_host_is_bounded_by_the_deadline() {
        let slow_status = saved_theme_within(
            STARTUP_THEME_DEADLINE,
            async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                status(StoreState::Open)
            },
            || async { Ok("dark".to_string()) },
        );
        let started = tokio::time::Instant::now();
        assert_eq!(slow_status.await, None);
        assert_eq!(started.elapsed(), STARTUP_THEME_DEADLINE);

        let slow_settings = saved_theme_within(
            STARTUP_THEME_DEADLINE,
            async { status(StoreState::Open) },
            || async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok("dark".to_string())
            },
        );
        let started = tokio::time::Instant::now();
        assert_eq!(slow_settings.await, None);
        assert_eq!(started.elapsed(), STARTUP_THEME_DEADLINE);
    }

    /// The theme this test app wears; other tests share the process-wide
    /// palette, but not this app's global.
    fn look(cx: &gpui::TestAppContext) -> Option<ui::theme::Preference> {
        cx.read(|cx| {
            cx.try_global::<ui::theme::GlobalTheme>()
                .map(|theme| theme.preference)
        })
    }

    /// Finishes startup with "dark" read while the store was Open, and
    /// counts how often the main window opened.
    fn finish(open: Rc<Cell<bool>>, cx: &mut gpui::TestAppContext) -> Rc<Cell<u32>> {
        let opened = Rc::new(Cell::new(0));
        let count = opened.clone();
        cx.spawn(|mut cx| async move {
            finish_startup(
                Some("dark".to_string()),
                move || open.get(),
                move |_| count.set(count.get() + 1),
                &mut cx,
            )
            .await
        })
        .detach();
        opened
    }

    /// The host can lock the store between the read and the first frame.
    #[gpui::test]
    fn a_store_locked_after_the_read_opens_without_its_theme(cx: &mut gpui::TestAppContext) {
        let _theme = ui::theme::TestThemeGuard::acquire();
        cx.update(|cx| ui::theme::apply_preference(standard_look(), cx));
        let opened = finish(Rc::new(Cell::new(false)), cx);
        cx.run_until_parked();
        assert_eq!(look(cx), Some(standard_look()));
        assert_eq!(opened.get(), 1, "the window opens all the same");

        let opened = finish(Rc::new(Cell::new(true)), cx);
        cx.run_until_parked();
        assert_eq!(look(cx), Some(ui::theme::Preference::Dark));
        assert_eq!(opened.get(), 1);
    }

    /// A Quit started before the window exists holds it back until the Quit
    /// is cancelled; a store that locked meanwhile opens in the standard theme.
    #[gpui::test]
    fn a_quit_in_progress_holds_the_window_until_it_is_cancelled(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let _theme = ui::theme::TestThemeGuard::acquire();
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap());
        cx.update(|cx| {
            cx.set_global(DesktopLifecycle {
                backend,
                updater: crate::update::Controller::new(false),
                remote_enabled: Default::default(),
                store_resident: Default::default(),
                can_background: false,
                closing: Default::default(),
                quit_completed: Default::default(),
                quit_requested: Default::default(),
                frontend_detached: Default::default(),
                #[cfg(target_os = "windows")]
                update_restart_pending: Default::default(),
            })
        });
        let start_quit = |cx: &mut gpui::TestAppContext| {
            cx.update(|cx| {
                let lifecycle = cx.global::<DesktopLifecycle>();
                lifecycle.closing.set(true);
                lifecycle.quit_requested.set(true);
            })
        };

        start_quit(cx);
        let opened = finish(Rc::new(Cell::new(true)), cx);
        cx.run_until_parked();
        cx.executor().advance_clock(STARTUP_QUIT_POLL * 5);
        cx.run_until_parked();
        assert_eq!(opened.get(), 0, "no window opens while quitting");
        assert_eq!(
            look(cx),
            Some(ui::theme::Preference::Dark),
            "the quit prompt already wears the saved theme"
        );
        cx.update(cancel_quit);
        cx.executor().advance_clock(STARTUP_QUIT_POLL);
        cx.run_until_parked();
        assert_eq!(
            opened.get(),
            1,
            "a cancelled Quit leaves the app its window"
        );
        cx.executor().advance_clock(STARTUP_QUIT_POLL * 5);
        cx.run_until_parked();
        assert_eq!(opened.get(), 1);

        start_quit(cx);
        let open = Rc::new(Cell::new(true));
        let opened = finish(open.clone(), cx);
        cx.run_until_parked();
        assert_eq!(look(cx), Some(ui::theme::Preference::Dark));
        open.set(false);
        cx.update(cancel_quit);
        cx.executor().advance_clock(STARTUP_QUIT_POLL);
        cx.run_until_parked();
        assert_eq!(opened.get(), 1);
        assert_eq!(
            look(cx),
            Some(standard_look()),
            "a store locked during the prompt opens without its theme"
        );
    }
}

#[cfg(test)]
mod maintenance_tests;
#[cfg(test)]
mod remote_sidebar_tests;

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn quit_retry_accepts_disconnected_flush_only_after_verified_owner_release() {
        let stop_calls = std::cell::Cell::new(0);
        let result = super::finish_quit_shutdown(
            async { Err("The host disconnected".to_string()) },
            async { Ok(true) },
            async {
                stop_calls.set(stop_calls.get() + 1);
                Ok(())
            },
        )
        .await;
        assert!(result.is_ok());
        assert_eq!(stop_calls.get(), 0);
    }

    #[tokio::test]
    async fn failed_save_keeps_live_or_unverified_owner_and_never_requests_stop() {
        for stopped in [Ok(false), Err("Ownership is unknown".to_string())] {
            let stop_calls = std::cell::Cell::new(0);
            let result = super::finish_quit_shutdown(
                async { Err("Unsaved source remains in the host".to_string()) },
                async { stopped },
                async {
                    stop_calls.set(stop_calls.get() + 1);
                    Ok(())
                },
            )
            .await;
            assert_eq!(result.unwrap_err(), "Unsaved source remains in the host");
            assert_eq!(stop_calls.get(), 0);
        }
    }

    #[tokio::test]
    async fn successful_flush_still_requires_completed_stop() {
        let stop_calls = std::cell::Cell::new(0);
        let stopped_probes = std::cell::Cell::new(0);
        let result = super::finish_quit_shutdown(
            async { Ok(()) },
            async {
                stopped_probes.set(stopped_probes.get() + 1);
                Ok(false)
            },
            async {
                stop_calls.set(stop_calls.get() + 1);
                Err("The owner is still draining".to_string())
            },
        )
        .await;
        assert_eq!(result.unwrap_err(), "The owner is still draining");
        assert_eq!(stop_calls.get(), 1);
        assert_eq!(stopped_probes.get(), 0);
    }

    #[test]
    fn quit_warning_preserves_all_counts_when_switching_locale() {
        let _locale = ui::i18n::TestLocalizationGuard::enable();
        // The body omits zero counts, so an idle host with only the API
        // listener lists no items.
        let items = |count: usize, singular: [&str; 5], plural: [&str; 5]| {
            if count == 0 {
                Vec::new()
            } else {
                let labels = if count == 1 { singular } else { plural };
                labels
                    .iter()
                    .map(|label| format!("{count} {label}"))
                    .collect::<Vec<_>>()
            }
        };
        for count in [0, 1, 2] {
            let prompt = QuitPrompt {
                kind: QuitPromptKind::Confirm(HostActivity {
                    running_tasks: count,
                    acp_clients: count,
                    remote_controllers: count,
                    background_tasks: count,
                    local_api_running: true,
                    local_api_requests: count,
                }),
                messages: Default::default(),
            };
            let english = items(
                count,
                [
                    "running task",
                    "attached editor",
                    "remote controller",
                    "background job",
                    "API request",
                ],
                [
                    "running tasks",
                    "attached editors",
                    "remote controllers",
                    "background jobs",
                    "API requests",
                ],
            );
            let spanish = items(
                count,
                [
                    "tarea en ejecución",
                    "editor conectado",
                    "controlador remoto",
                    "trabajo en segundo plano",
                    "solicitud de API",
                ],
                [
                    "tareas en ejecución",
                    "editores conectados",
                    "controladores remotos",
                    "trabajos en segundo plano",
                    "solicitudes de API",
                ],
            );
            let german = items(
                count,
                [
                    "laufende Aufgabe",
                    "verbundener Editor",
                    "Fernsteuerung",
                    "Hintergrundauftrag",
                    "API-Anfrage",
                ],
                [
                    "laufende Aufgaben",
                    "verbundene Editoren",
                    "Fernsteuerungen",
                    "Hintergrundaufträge",
                    "API-Anfragen",
                ],
            );
            for (locale, labels, api_clause, closing) in [
                (
                    "en",
                    english.clone(),
                    ", including the local API,",
                    "and then closes",
                ),
                (
                    "es",
                    spanish,
                    ", incluida la API local,",
                    "y luego Maple se cierra",
                ),
                (
                    "de",
                    german,
                    ", einschließlich der lokalen API,",
                    "danach schließt sich Maple",
                ),
                (
                    "en",
                    english,
                    ", including the local API,",
                    "and then closes",
                ),
            ] {
                ui::i18n::apply_preference(Some(locale));
                let (_, detail, retry) = prompt.presentation();
                assert!(!retry);
                for label in &labels {
                    assert!(detail.contains(label.as_str()), "{detail}");
                }
                assert!(detail.contains(api_clause), "{detail}");
                assert!(detail.contains(closing), "{detail}");
                assert!(
                    matches!(&prompt.kind, QuitPromptKind::Confirm(activity) if activity.needs_confirmation())
                );
            }
        }
    }

    #[test]
    fn native_cached_failure_and_shutdown_guidance_follow_locale() {
        let _locale = ui::i18n::TestLocalizationGuard::enable();
        let failure = maple_agent::store::PersistenceFailure {
            store_id: Some("stable-store".into()),
            revision: 1,
            reason: maple_agent::store::PersistenceFailureReason::DiskFull,
        };
        let notice = persistence_feedback_message(&failure, true);
        let mut startup = StartupError::new("external detail".into());
        startup.requires_completed_stop = true;
        assert!(!startup.finish_required_stop(Err("external error detail".into())));
        for (locale, phrase) in [("es", "Mantén"), ("en", "Keep"), ("es", "Mantén")] {
            ui::i18n::apply_preference(Some(locale));
            assert!(notice.resolve().contains(phrase));
            let rendered = startup.localized_message.as_ref().unwrap().resolve();
            assert!(rendered.contains(phrase));
            assert!(rendered.contains("external error detail"));
            assert!(!startup.close_is_allowed());
            assert_eq!(failure.store_id.as_deref(), Some("stable-store"));
        }
        assert!(startup.finish_required_stop(Ok(())));
        assert!(startup.close_is_allowed());
    }

    #[test]
    fn disk_full_guidance_keeps_unsaved_open_sessions_alive_and_allows_restart_after_failed_open() {
        let failure = maple_agent::store::PersistenceFailure {
            store_id: Some("fixture-generation".into()),
            revision: 1,
            reason: maple_agent::store::PersistenceFailureReason::DiskFull,
        };
        let open = super::persistence_feedback_message(&failure, true).resolve();
        assert!(open.contains("Keep Maple open"));
        assert!(open.contains("retry saving"));
        assert!(!open.contains("quit and reopen"));
        let unopened = super::persistence_feedback_message(&failure, false).resolve();
        assert!(unopened.contains("quit and reopen Maple"));
        assert!(unopened.contains("unlock again if prompted"));
    }

    #[test]
    fn computer_connection_retries_are_independent_and_not_started_twice() {
        let now = std::time::Instant::now();
        let mut computer = super::RemoteComputer {
            name: "Office".into(),
            grant: [0; 16],
            chat: None,
            attempt: super::ConnectionAttempt::Idle,
        };
        assert!(computer.should_connect(now));
        computer.begin_connect(1, false);
        assert!(!computer.should_connect(now));
        computer.attempt = super::ConnectionAttempt::Failed {
            message: "Offline".into(),
            retry_at: now + std::time::Duration::from_secs(30),
        };
        assert!(!computer.should_connect(now));
        assert!(computer.should_connect(now + std::time::Duration::from_secs(30)));
        let other = super::RemoteComputer {
            name: "Laptop".into(),
            grant: [1; 16],
            chat: None,
            attempt: super::ConnectionAttempt::Idle,
        };
        assert!(other.should_connect(now));
    }

    #[test]
    fn automatic_retry_keeps_offline_status_until_clicked() {
        let mut computer = super::RemoteComputer {
            name: "Office".into(),
            grant: [0; 16],
            chat: None,
            attempt: super::ConnectionAttempt::Failed {
                message: "Offline".into(),
                retry_at: std::time::Instant::now(),
            },
        };
        let before = computer.pending("east".into());
        assert!(!before.loading);

        computer.begin_connect(1, true);
        let checking = computer.pending("east".into());
        assert_eq!(checking.error, before.error);
        assert_eq!(checking.loading, before.loading);

        assert!(computer.reveal_connection());
        let clicked = computer.pending("east".into());
        assert!(clicked.loading);
        assert_eq!(clicked.error, None);
        assert!(!computer.reveal_connection());
    }

    #[test]
    fn cold_catalog_protocol_refusal_stops_only_automatic_mismatch_retries() {
        use crate::remote::wire::{Error, Refusal};

        let now = std::time::Instant::now();
        for (message, mismatch) in [
            (
                Refusal::terminal(Error::Incompatible.to_string()).into_error(),
                true,
            ),
            (Error::Disconnected.to_string(), false),
            (
                Refusal::terminal("Remote control grant is missing or revoked").into_error(),
                false,
            ),
            (
                Refusal::terminal(Error::InvalidFrame.to_string()).into_error(),
                false,
            ),
        ] {
            let computer = super::RemoteComputer {
                name: "Office".into(),
                grant: [7; 16],
                chat: None,
                attempt: super::ConnectionAttempt::Failed {
                    message: message.clone(),
                    retry_at: now + std::time::Duration::from_secs(30),
                },
            };
            assert!(!computer.should_connect(now));
            assert_eq!(
                computer.should_connect(now + std::time::Duration::from_secs(3600)),
                !mismatch,
                "{message}"
            );
            assert_eq!(
                computer.error().as_deref(),
                Some(if mismatch {
                    "Update required — select to retry after updating"
                } else {
                    &message
                })
            );
        }
    }

    #[gpui::test]
    fn cold_catalog_protocol_refusal_allows_explicit_navigation_retry(
        cx: &mut gpui::TestAppContext,
    ) {
        let app = project_shell(cx);
        app.update(cx, |app, cx| {
            let computer = app.remote_computers.get_mut("east").unwrap();
            computer.chat = None;
            computer.attempt = ConnectionAttempt::Failed {
                message: crate::remote::wire::Refusal::terminal(
                    crate::remote::wire::Error::Incompatible.to_string(),
                )
                .into_error(),
                retry_at: std::time::Instant::now(),
            };
            assert!(!computer.should_connect(std::time::Instant::now()));
            // Exercise dispatch, without allowing this fixture to connect to
            // a developer's host: the backend rejects before any IPC or spawn.
            app.backend.retire_after_update();
            app.navigate(
                Navigate {
                    computer: Some("east".into()),
                    destination: Destination::Overview,
                },
                cx,
            );
            assert_eq!(app.next_connection_attempt, 1);
            assert!(matches!(
                app.remote_computers["east"].attempt,
                ConnectionAttempt::Connecting {
                    id: 1,
                    previous_error: None
                }
            ));
            assert!(app.requested_navigation.is_some());
            assert_eq!(app.remote_computers["east"].grant, [1; 16]);
        });
    }

    #[test]
    fn password_and_incomplete_setup_remain_resident_when_window_closes() {
        use maple_agent::store::StoreState;
        let mut status = super::DesktopStoreStatus {
            state: StoreState::Open,
            mode: "password".into(),
            setup_operation_id: None,
            store_id: Some("generation".into()),
            completion_notice: None,
            mode_change_notice: None,
            persistence_status: maple_agent::store::PersistenceStatus::default(),
            local_api_running: false,
        };
        assert!(status.keeps_resident());
        status.state = StoreState::Locked;
        assert!(!status.keeps_resident());
        status.mode = "plain".into();
        status.state = StoreState::Maintenance;
        assert!(status.keeps_resident());
        status.state = StoreState::NeedsSetup;
        status.setup_operation_id = Some("incomplete-rekey".into());
        assert!(status.keeps_resident());
        status.setup_operation_id = None;
        status.state = StoreState::Open;
        assert!(!status.keeps_resident());
    }

    #[test]
    fn attention_notice_survives_form_loss_and_is_presented_once_per_operation() {
        let mut status: super::DesktopStoreStatus = serde_json::from_value(serde_json::json!({
            "state": {"state": "open"},
            "mode": "password",
            "completion_notice": {
                "operation_id": "first-operation",
                "message": "Keep both passwords until synchronization finishes.",
                "is_error": false, "requires_attention": true
            }
        }))
        .unwrap();
        let mut seen = None;
        assert_eq!(
            status
                .fresh_completion_notice(&mut seen)
                .map(|text| text.resolve())
                .as_deref(),
            Some("Keep both passwords until synchronization finishes.")
        );
        // Dismissing the visible string must not make the host's next poll
        // redisplay its still-latched copy.
        assert!(status.fresh_completion_notice(&mut seen).is_none());
        status.completion_notice = None;
        assert!(status.fresh_completion_notice(&mut seen).is_none());
        status.completion_notice = Some(super::StoreCompletionNotice {
            operation: ui::store_gate::StoreOperationNotice {
                label: None,
                pending: false,
                failure: None,
                operation_id: "second-operation".into(),
                message: "The operation could not finish.".into(),
                is_error: true,
                requires_attention: true,
            },
            inline_password_success: false,
            ui_operation_id: None,
            mode_notice_id: None,
        });
        assert_eq!(
            status
                .fresh_completion_notice(&mut seen)
                .map(|text| text.resolve())
                .as_deref(),
            Some("The operation could not finish.")
        );
    }

    #[test]
    fn retained_desktop_completion_reformats_without_consuming_a_deferred_notice() {
        let _locale = ui::i18n::TestLocalizationGuard::enable();
        let status: DesktopStoreStatus = serde_json::from_value(serde_json::json!({
            "state": {"state": "open"}, "mode": "password", "store_id": "current",
            "completion_notice": {
                "operation_id": "password-change", "message": "Original host fallback",
                "label": "change_store_password", "pending": true,
                "is_error": false, "requires_attention": true,
                "inline_password_success": true, "ui_operation_id": "form-operation"
            }
        }))
        .unwrap();
        let (mut seen, mut visible, mut is_error) = (None, None, false);
        assert!(status.matches_pending_password_operation(Some("form-operation")));
        assert!(!status.reconcile_password_completion_notice(
            &mut seen,
            &mut visible,
            &mut is_error,
            true,
            None,
        ));
        assert!(seen.is_none());
        assert!(visible.is_none());
        assert!(status.reconcile_password_completion_notice(
            &mut seen,
            &mut visible,
            &mut is_error,
            false,
            None,
        ));
        for (locale, expected) in [
            ("en", "Your unlock password changed on this computer."),
            (
                "es",
                "Tu contraseña de desbloqueo cambió en esta computadora.",
            ),
            ("en", "Your unlock password changed on this computer."),
        ] {
            ui::i18n::apply_preference(Some(locale));
            assert!(visible.as_ref().unwrap().resolve().starts_with(expected));
            assert!(!status.reconcile_password_completion_notice(
                &mut seen,
                &mut visible,
                &mut is_error,
                false,
                None,
            ));
            assert_eq!(seen.as_deref(), Some("password-change"));
            assert!(!is_error);
            assert_eq!(
                status.completion_notice.as_ref().unwrap().operation.message,
                "Original host fallback"
            );
        }
        // Handling this exact inline success clears only its own fallback.
        assert!(status.reconcile_password_completion_notice(
            &mut seen,
            &mut visible,
            &mut is_error,
            false,
            Some("password-change"),
        ));
        assert!(visible.is_none());
    }

    #[test]
    fn desktop_completion_preserves_legacy_and_unknown_failure_fallbacks() {
        let _locale = ui::i18n::TestLocalizationGuard::enable();
        for metadata in [
            serde_json::json!({}),
            serde_json::json!({"label": "future-operation", "pending": true}),
            // Unknown failure takes precedence over an otherwise known label.
            serde_json::json!({"label": "unlock", "failure": {
                "code": "future-failure", "message": "Opaque diagnostic"
            }}),
        ] {
            let mut notice = serde_json::json!({
                "operation_id": "legacy", "message": "Opaque diagnostic",
                "is_error": true, "requires_attention": true
            });
            notice
                .as_object_mut()
                .unwrap()
                .extend(metadata.as_object().unwrap().clone());
            let status: DesktopStoreStatus = serde_json::from_value(serde_json::json!({
                "state": {"state": "open"}, "mode": "plain", "completion_notice": notice
            }))
            .unwrap();
            let (mut seen, mut visible, mut is_error) = (None, None, false);
            assert!(status.reconcile_completion_notice(&mut seen, &mut visible, &mut is_error));
            for locale in ["en", "es", "en"] {
                ui::i18n::apply_preference(Some(locale));
                assert_eq!(
                    visible.as_ref().unwrap().resolve().as_ref(),
                    "Opaque diagnostic"
                );
                assert!(!status.reconcile_completion_notice(
                    &mut seen,
                    &mut visible,
                    &mut is_error
                ));
                assert!(is_error);
            }
        }
    }

    #[test]
    fn store_status_without_completion_notice_remains_compatible() {
        let status: super::DesktopStoreStatus = serde_json::from_value(serde_json::json!({
            "state": {"state": "open"}, "mode": "plain"
        }))
        .unwrap();
        assert!(status.completion_notice.is_none());
        assert!(status.current_mode_notice().is_none());
    }

    #[test]
    fn routine_success_never_becomes_a_global_dialog_even_if_its_form_is_gone() {
        let status: super::DesktopStoreStatus = serde_json::from_value(serde_json::json!({
            "state":{"state":"open"},"mode":"password",
            "completion_notice":{"operation_id":"completed","message":"Encryption enabled.","is_error":false,
                "inline_password_success":true,"requires_attention":false,"ui_operation_id":"mine","mode_notice_id":"durable"}
        })).unwrap();
        assert!(status.matches_pending_password_operation(Some("mine")));
        assert!(!status.matches_pending_password_operation(Some("another-client")));
        let (mut seen, mut visible, mut error) = (None, None, false);
        assert!(!status.reconcile_password_completion_notice(
            &mut seen,
            &mut visible,
            &mut error,
            true,
            None
        ));
        assert!(seen.is_none());
        assert!(!status.reconcile_password_completion_notice(
            &mut seen,
            &mut visible,
            &mut error,
            false,
            None
        ));
        assert_eq!(seen.as_deref(), Some("completed"));
        assert!(visible.is_none());
        assert!(!error);
        seen = Some("newer-error".into());
        visible = Some("Saving still needs attention.".into());
        error = true;
        assert!(!status.reconcile_password_completion_notice(
            &mut seen,
            &mut visible,
            &mut error,
            false,
            Some("completed")
        ));
        assert_eq!(
            visible.as_ref().map(UiText::resolve).as_deref(),
            Some("Saving still needs attention.")
        );
        assert!(error);
    }

    #[test]
    fn reset_setup_and_recovery_successes_are_not_fallback_dialogs() {
        for message in [
            "Maple local data is ready.",
            "Local data was erased. Choose how to set up Maple.",
            "The local store repair finished.",
            "Readable local data was saved. The damaged copy was kept.",
        ] {
            let status: super::DesktopStoreStatus = serde_json::from_value(serde_json::json!({
                "state":{"state":"open"},"mode":"plain",
                "completion_notice":{"operation_id":"routine","message":message,"is_error":false,"requires_attention":false}
            })).unwrap();
            let mut seen = None;
            assert!(status.fresh_completion_notice(&mut seen).is_none());
            assert_eq!(seen.as_deref(), Some("routine"));
        }
    }

    #[test]
    fn successful_unlock_clears_prior_error_and_preserves_durable_and_current_notices() {
        let mut status: super::DesktopStoreStatus = serde_json::from_value(serde_json::json!({
            "state": {"state": "locked"}, "mode": "password", "store_id": "current",
            "completion_notice": {
                "operation_id": "wrong-password",
                "message": "That password didn't unlock Maple.", "is_error": true
            },
            "mode_change_notice": {
                "store_id": "current", "notice_id": "saved-mode-change",
                "message": "An unlock password was set on this computer."
            }
        }))
        .unwrap();
        let mut seen = None;
        let mut visible = None;
        let mut is_error = false;
        assert!(status.reconcile_completion_notice(&mut seen, &mut visible, &mut is_error));
        assert_eq!(
            visible.as_ref().map(UiText::resolve).as_deref(),
            Some("That password didn't unlock Maple.")
        );
        assert!(is_error);

        // A successful unlock can arrive from another local client. Its Open
        // status has no volatile completion notice, but keeps the durable one.
        status.state = maple_agent::store::StoreState::Open;
        status.completion_notice = None;
        assert!(status.reconcile_completion_notice(&mut seen, &mut visible, &mut is_error));
        assert!(visible.is_none());
        assert!(!is_error);
        assert_eq!(
            status.current_mode_notice().unwrap().notice_id,
            "saved-mode-change"
        );

        // Failure of a later operation while already Open remains visible as
        // long as that actual failed result remains the host's current latch.
        status.completion_notice = Some(super::StoreCompletionNotice {
            operation: ui::store_gate::StoreOperationNotice {
                label: None,
                pending: false,
                failure: None,
                operation_id: "failed-remove".into(),
                message: "The current password was incorrect.".into(),
                is_error: true,
                requires_attention: true,
            },
            inline_password_success: false,
            ui_operation_id: None,
            mode_notice_id: None,
        });
        assert!(status.reconcile_completion_notice(&mut seen, &mut visible, &mut is_error));
        assert!(!status.reconcile_completion_notice(&mut seen, &mut visible, &mut is_error));
        assert_eq!(
            visible.as_ref().map(UiText::resolve).as_deref(),
            Some("The current password was incorrect.")
        );
        assert!(is_error);

        // A committed operation's synchronization warning is not an obsolete
        // unlock error and must survive a status with no volatile result.
        status.completion_notice = Some(super::StoreCompletionNotice {
            operation: ui::store_gate::StoreOperationNotice {
                label: None,
                pending: false,
                failure: None,
                operation_id: "committed-with-warning".into(),
                message: "Keep both passwords until synchronization finishes.".into(),
                is_error: false,
                requires_attention: true,
            },
            inline_password_success: false,
            ui_operation_id: None,
            mode_notice_id: None,
        });
        assert!(status.reconcile_completion_notice(&mut seen, &mut visible, &mut is_error));
        status.completion_notice = None;
        assert!(!status.reconcile_completion_notice(&mut seen, &mut visible, &mut is_error));
        assert_eq!(
            visible.as_ref().map(UiText::resolve).as_deref(),
            Some("Keep both passwords until synchronization finishes.")
        );
    }

    #[test]
    fn durable_mode_notice_survives_new_frontend_and_rejects_other_generation() {
        let input = serde_json::json!({
            "state": {"state": "open"}, "mode": "password", "store_id": "current",
            "mode_change_notice": {
                "store_id": "current", "notice_id": "committed-change",
                "message": "Encryption is on for this computer."
            }
        });
        let first: super::DesktopStoreStatus = serde_json::from_value(input.clone()).unwrap();
        let mut restarted: super::DesktopStoreStatus = serde_json::from_value(input).unwrap();
        assert_eq!(first.current_mode_notice(), restarted.current_mode_notice());
        assert!(restarted.current_mode_notice().is_some());
        restarted.store_id = Some("replacement".into());
        assert!(restarted.current_mode_notice().is_none());
        restarted.store_id = Some("current".into());
        restarted.state = maple_agent::store::StoreState::Locked;
        assert!(restarted.current_mode_notice().is_none());
    }

    #[test]
    fn guarded_startup_error_requires_verified_stop_before_close() {
        let mut startup = super::StartupError::new("Native startup hook failed".into());
        startup.requires_completed_stop = true;
        startup.stopping = true;
        assert!(!startup.close_is_allowed());
        assert!(!startup.finish_required_stop(Err("Fixture stop timeout".into())));
        assert!(!startup.stopping);
        assert!(!startup.close_is_allowed());
        assert!(startup.requires_completed_stop);
        assert!(
            startup
                .localized_message
                .as_ref()
                .unwrap()
                .resolve()
                .contains("Keep this window open")
        );
        startup.stopping = true;
        assert!(!startup.close_is_allowed());
        assert!(startup.finish_required_stop(Ok(())));
        assert!(startup.close_is_allowed());
        assert!(!startup.requires_completed_stop);
        assert!(!startup.stopping);
    }

    #[test]
    fn incompatible_existing_host_error_keeps_ordinary_close() {
        let startup = super::StartupError::new("Incompatible Maple host or profile".into());
        assert!(startup.close_is_allowed());
        assert!(startup.retry_backend.is_none());
    }

    #[test]
    fn startup_error_status_target_grows_once_for_a_status_and_preserves_width() {
        let mut narrow_handled = false;
        // A status replaces the failure: grow once, preserving the width.
        let narrow = super::startup_error_status_target(
            gpui::Size {
                width: px(600.),
                height: px(440.),
            },
            true,
            &mut narrow_handled,
        );
        assert_eq!(
            narrow,
            Some(gpui::Size {
                width: px(600.),
                height: px(480.)
            })
        );
        // A user's widen survives the growth.
        let mut widened_handled = false;
        let widened = super::startup_error_status_target(
            gpui::Size {
                width: px(700.),
                height: px(440.),
            },
            true,
            &mut widened_handled,
        );
        assert_eq!(
            widened,
            Some(gpui::Size {
                width: px(700.),
                height: px(480.)
            })
        );
        // No status, no growth: the failure-only window already fits.
        let mut plain_handled = false;
        let plain = super::startup_error_status_target(
            gpui::Size {
                width: px(600.),
                height: px(440.),
            },
            false,
            &mut plain_handled,
        );
        assert_eq!(plain, None);
        assert!(!plain_handled);
        // Once grown, never again: a later shrink is the user's choice.
        let regrown = super::startup_error_status_target(
            gpui::Size {
                width: px(600.),
                height: px(300.),
            },
            true,
            &mut narrow_handled,
        );
        assert_eq!(regrown, None);
        // The guarded 520px window already fits the status stack.
        let mut tall_handled = false;
        let tall = super::startup_error_status_target(
            gpui::Size {
                width: px(640.),
                height: px(520.),
            },
            true,
            &mut tall_handled,
        );
        assert_eq!(tall, None);
        // Its first status is consumed too: a later user shrink stays put.
        assert_eq!(
            super::startup_error_status_target(
                gpui::Size {
                    width: px(640.),
                    height: px(300.),
                },
                true,
                &mut tall_handled,
            ),
            None
        );
    }

    #[gpui::test]
    fn completed_startup_stop_keeps_the_original_error_for_support(cx: &mut gpui::TestAppContext) {
        let _locale = ui::i18n::TestLocalizationGuard::enable();
        let original = "Maple's active native application delegate is FixtureDelegate, \
                        not derived from the reviewed GPUIApplicationDelegate";
        let startup = cx.new(|_| {
            let mut startup = super::StartupError::new(original.into());
            startup.requires_completed_stop = true;
            startup.diagnostics.log_display = "~/fixture/logs/maple-agent.log".into();
            startup
        });
        startup.update(cx, |startup, cx| {
            assert!(startup.finish_required_stop(Ok(())));
            assert_eq!(startup.message, original);
            startup.copy_details(cx);
            assert!(startup.details_copied);
        });
        let report = cx.read_from_clipboard().unwrap().text().unwrap();
        let lines = report.lines().collect::<Vec<_>>();
        assert_eq!(
            lines[0],
            format!(
                "{} {} ({})",
                crate::profile::DISPLAY_NAME,
                env!("CARGO_PKG_VERSION"),
                env!("MAPLE_GIT_SOURCE_SHA")
                    .get(..12)
                    .unwrap_or(env!("MAPLE_GIT_SOURCE_SHA"))
            )
        );
        assert_eq!(lines[1], crate::system_info::os_description());
        assert_eq!(lines[2], format!("Startup error: {original}"));
        assert_eq!(
            lines[3],
            "Status: The Maple host has stopped. You can close Maple and try starting it again."
        );
        assert_eq!(lines[4], "Log file: ~/fixture/logs/maple-agent.log");
        assert_eq!(lines.len(), 5);

        // Support labels stay English; only the shown status follows the locale.
        ui::i18n::apply_preference(Some("es"));
        let spanish = startup.read_with(cx, |startup, _| startup.details_report());
        assert!(spanish.contains(&format!("Startup error: {original}")));
        assert!(!spanish.contains("The Maple host has stopped"));
        ui::i18n::apply_preference(Some("en"));
    }

    #[test]
    fn startup_error_without_a_status_reports_only_the_error() {
        let mut startup = super::StartupError::new("Could not open the store".into());
        startup.diagnostics.log_display = "~/logs/maple-agent.log".into();
        let report = startup.details_report();
        assert!(report.contains("\nStartup error: Could not open the store\n"));
        assert!(!report.contains("Status:"));
        assert!(report.ends_with("Log file: ~/logs/maple-agent.log\n"));
    }

    #[test]
    fn startup_log_path_hides_the_home_folder() {
        let separator = std::path::MAIN_SEPARATOR;
        let home = std::path::PathBuf::from(format!("{separator}home{separator}person"));
        let log = home.join("store-v1").join("logs").join("maple-agent.log");
        let shown = super::home_relative_path(&log, Some(&home));
        let prefix = if cfg!(windows) { "%USERPROFILE%" } else { "~" };
        assert_eq!(
            shown,
            format!("{prefix}{separator}store-v1{separator}logs{separator}maple-agent.log")
        );
        let elsewhere = std::path::PathBuf::from(format!("{separator}srv{separator}maple.log"));
        assert_eq!(
            super::home_relative_path(&elsewhere, Some(&home)),
            elsewhere.display().to_string()
        );
        assert_eq!(
            super::home_relative_path(&log, None),
            log.display().to_string()
        );
    }

    use super::*;

    struct NativeDialogHost {
        dialog: Option<Entity<NativeDialog>>,
    }

    impl Render for NativeDialogHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            match &self.dialog {
                Some(dialog) => dialog.clone().into_any_element(),
                None => div().into_any_element(),
            }
        }
    }

    fn native_dialog_in_window(
        cx: &mut gpui::TestAppContext,
    ) -> (
        Entity<NativeDialogHost>,
        tokio::sync::oneshot::Receiver<usize>,
        &mut gpui::VisualTestContext,
    ) {
        let answer = std::rc::Rc::new(std::cell::RefCell::new(None));
        let result = answer.clone();
        let (host, cx) = cx.add_window_view(move |window, cx| {
            let (sender, receiver) = tokio::sync::oneshot::channel();
            let dialog = NativeDialog::view(
                tr("native-keep-open-title"),
                tr("native-no-tray"),
                vec![
                    NativeDialogButton::calm("native-keep-open-keep", tr("native-keep-open")),
                    NativeDialogButton::accent("native-keep-open-quit", tr("native-quit-maple")),
                ],
                Some(sender),
                window,
                cx,
            );
            *result.borrow_mut() = Some(receiver);
            NativeDialogHost {
                dialog: Some(dialog),
            }
        });
        let receiver = answer.borrow_mut().take().unwrap();
        (host, receiver, cx)
    }

    fn native_dialog_window(cx: &mut gpui::TestAppContext) -> gpui::VisualTestContext {
        let mut found = None;
        for handle in cx.windows() {
            let is_dialog = cx.update(|cx| {
                handle
                    .update(cx, |_, window, _| {
                        window.root::<NativeDialog>().flatten().is_some()
                    })
                    .unwrap_or(false)
            });
            if is_dialog {
                found = Some(handle);
                break;
            }
        }
        let handle = found.expect("a native dialog window");
        gpui::VisualTestContext::from_window(handle, cx)
    }

    #[gpui::test]
    fn native_dialog_keyboard_answers_calm_then_accent(cx: &mut gpui::TestAppContext) {
        let _localization = ui::i18n::TestLocalizationGuard::enable();
        // Escape and Enter both answer the calm action, which starts
        // focused, as the OS alert's default button was the safe one.
        for keystrokes in ["escape", "enter"] {
            let (_host, mut answer, cx) = native_dialog_in_window(cx);
            cx.simulate_keystrokes(keystrokes);
            assert_eq!(answer.try_recv().unwrap(), 0, "{keystrokes}");
        }
        // Tab moves to the accent action and Enter answers it.
        let (_host, mut answer, cx) = native_dialog_in_window(cx);
        cx.simulate_keystrokes("tab enter");
        assert_eq!(answer.try_recv().unwrap(), 1);
    }

    #[gpui::test]
    fn native_dialog_click_answers_the_clicked_pill(cx: &mut gpui::TestAppContext) {
        let _localization = ui::i18n::TestLocalizationGuard::enable();
        let (_host, mut answer, cx) = native_dialog_in_window(cx);
        let quit = cx.debug_bounds("native-keep-open-quit").unwrap();
        let center = quit.center() - gpui::point(px(0.), px(0.));
        cx.simulate_click(center, gpui::Modifiers::default());
        assert_eq!(answer.try_recv().unwrap(), 1);
    }

    fn about_dialog_in_window(
        cx: &mut gpui::TestAppContext,
    ) -> (
        Entity<NativeDialogHost>,
        tokio::sync::oneshot::Receiver<usize>,
        &mut gpui::VisualTestContext,
    ) {
        let answer = std::rc::Rc::new(std::cell::RefCell::new(None));
        let result = answer.clone();
        let (host, cx) = cx.add_window_view(move |window, cx| {
            let (sender, receiver) = tokio::sync::oneshot::channel();
            let dialog = NativeDialog::view_with_default(
                crate::profile::DISPLAY_NAME.into(),
                "Version 0.0.0".into(),
                vec![
                    NativeDialogButton::calm(
                        "native-about-show-log",
                        tr("native-startup-show-log"),
                    ),
                    NativeDialogButton::accent("native-about-ok", tr("native-ok")),
                ],
                1,
                Some(sender),
                window,
                cx,
            );
            *result.borrow_mut() = Some(receiver);
            NativeDialogHost {
                dialog: Some(dialog),
            }
        });
        let receiver = answer.borrow_mut().take().unwrap();
        (host, receiver, cx)
    }

    #[gpui::test]
    fn about_native_dialog_dismisses_on_escape_enter_space_and_reveals_only_when_selected(
        cx: &mut gpui::TestAppContext,
    ) {
        let _localization = ui::i18n::TestLocalizationGuard::enable();

        // Escape, Enter, and Space all dismiss with OK (index 1), never Show log file (index 0).
        for keystrokes in ["escape", "enter", "space"] {
            let (_host, mut answer, cx) = about_dialog_in_window(cx);
            cx.simulate_keystrokes(keystrokes);
            assert_eq!(answer.try_recv().unwrap(), 1, "{keystrokes}");
        }

        // Tab moves from OK to Show log file; Enter then activates Show log file (index 0).
        let (_host, mut answer, cx) = about_dialog_in_window(cx);
        cx.simulate_keystrokes("tab enter");
        assert_eq!(answer.try_recv().unwrap(), 0);

        // Explicit click on Show log file answers index 0.
        let (_host, mut answer, cx) = about_dialog_in_window(cx);
        let show_log = cx.debug_bounds("native-about-show-log").unwrap();
        cx.simulate_click(show_log.center(), gpui::Modifiers::default());
        assert_eq!(answer.try_recv().unwrap(), 0);

        // Closing the window answers nothing.
        let (host, mut answer, cx) = about_dialog_in_window(cx);
        host.update_in(cx, |host, window, cx| {
            let dialog = host.dialog.take().unwrap();
            dialog.update(cx, |dialog, cx| dialog.close(window, cx));
        });
        assert!(matches!(
            answer.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
    }

    #[gpui::test]
    fn closing_the_native_dialog_answers_nothing(cx: &mut gpui::TestAppContext) {
        let _localization = ui::i18n::TestLocalizationGuard::enable();
        let (host, mut answer, cx) = native_dialog_in_window(cx);
        host.update_in(cx, |host, window, cx| {
            let dialog = host.dialog.take().unwrap();
            dialog.update(cx, |dialog, cx| dialog.close(window, cx));
        });
        cx.run_until_parked();
        assert_eq!(
            answer.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        );
    }

    #[gpui::test]
    fn updater_subscription_survives_window_close_and_reopen(cx: &mut gpui::TestAppContext) {
        struct AppHost(Entity<MapleApp>);
        impl Render for AppHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }
        let app = project_shell(cx);
        let (updater, local_chat) = app.read_with(cx, |app, _| {
            (app.updater.clone(), app.local_chat.clone().unwrap())
        });
        let update_events = updater.subscribe();

        // Open the initial window around `app` and start the update subscription
        // via the production helper.
        let first_window = cx.add_window(|_, _| AppHost(app.clone()));
        assert_eq!(cx.windows().len(), 1);
        cx.update(|cx| spawn_update_subscription(app.clone(), update_events, cx));

        updater.set_test_state(crate::update::State::Checking);
        cx.run_until_parked();
        assert_eq!(
            local_chat.read_with(cx, |chat, _| chat.update_snapshot_for_test().state),
            crate::update::State::Checking
        );

        // Close the initial window (as closing to the system tray does on Linux/Windows)
        // while keeping `app` alive (held by tray/status owners).
        first_window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert!(cx.windows().is_empty());

        // Snapshots published while closed to the tray still reach `MapleApp`.
        let mut available = crate::update::Snapshot::initial();
        available.state = crate::update::State::Available;
        available.version = Some("0.0.33".into());
        updater.set_test_snapshot(available);
        cx.run_until_parked();
        assert_eq!(
            local_chat.read_with(cx, |chat, _| (
                chat.update_snapshot_for_test().state,
                chat.update_snapshot_for_test().version.clone(),
            )),
            (crate::update::State::Available, Some("0.0.33".into()))
        );

        // Reopen a second window with the same `MapleApp` entity and verify
        // subsequent updater snapshots continue arriving.
        let _second = cx.add_window(|_, _| AppHost(app.clone()));
        assert_eq!(cx.windows().len(), 1);
        let mut ready = crate::update::Snapshot::initial();
        ready.state = crate::update::State::Ready;
        ready.version = Some("0.0.33".into());
        ready.primary = Some(crate::update::UpdateAction::Restart);
        ready.primary_label = "Restart to Update";
        ready.show_banner = true;
        updater.set_test_snapshot(ready);
        cx.run_until_parked();
        assert_eq!(
            local_chat.read_with(cx, |chat, _| (
                chat.update_snapshot_for_test().state,
                chat.update_snapshot_for_test().version.clone(),
                chat.update_snapshot_for_test().primary,
            )),
            (
                crate::update::State::Ready,
                Some("0.0.33".into()),
                Some(crate::update::UpdateAction::Restart),
            )
        );
    }

    #[gpui::test]
    fn scratch_first_send_survives_same_computer_navigation_but_not_a_switch(
        cx: &mut gpui::TestAppContext,
    ) {
        let shell = project_shell(cx);
        shell.update(cx, |app, cx| {
            let local = app.local_chat.clone().unwrap();
            local.update(cx, |chat, cx| chat.begin_scratch_send_for_test(cx));
            let generation = local.read(cx).navigation_generation();
            assert!(local.read(cx).scratch_send_pending_for_test());

            app.navigate(
                Navigate {
                    computer: None,
                    destination: Destination::DraftProject("/another/project".into()),
                },
                cx,
            );
            assert_eq!(local.read(cx).navigation_generation(), generation);
            assert!(local.read(cx).scratch_send_pending_for_test());

            app.navigate(
                Navigate {
                    computer: Some("east".into()),
                    destination: Destination::Overview,
                },
                cx,
            );
            assert_ne!(local.read(cx).navigation_generation(), generation);
            assert!(!local.read(cx).scratch_send_pending_for_test());
            assert_eq!(app.selected_host.as_deref(), Some("east"));
        });
    }

    fn project_roots(name: &str) -> Vec<maple_agent::agent::RecentProjectRoot> {
        vec![maple_agent::agent::RecentProjectRoot {
            path: "/same/project".into(),
            name: name.into(),
            last_used_ms: 0,
            is_default_workspace: false,
            name_revision: 1,
        }]
    }

    pub(super) fn project_shell(cx: &mut gpui::TestAppContext) -> Entity<MapleApp> {
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        project_shell_locked(cx, &settings)
    }

    fn project_shell_locked(
        cx: &mut gpui::TestAppContext,
        settings: &parking_lot::ReentrantMutexGuard<'_, ()>,
    ) -> Entity<MapleApp> {
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap());
        project_shell_with_backend(cx, backend, settings)
    }

    pub(super) fn project_shell_with_backend(
        cx: &mut gpui::TestAppContext,
        backend: Arc<AgentBackend>,
        _settings: &parking_lot::ReentrantMutexGuard<'_, ()>,
    ) -> Entity<MapleApp> {
        cx.executor().allow_parking();
        let mut chat = |name: &str| {
            cx.new(|cx| {
                let mut chat = ChatScreen::new_without_start(backend.clone(), "user".into(), cx);
                let mut roots = project_roots(name);
                roots[0].name_revision = 0;
                chat.seed_projects_for_test(roots, cx);
                chat
            })
        };
        let local = chat("Local name");
        let east = chat("East name");
        let west = chat("West name");
        cx.new(|cx| {
            let settings = crate::settings::AppSettings::default();
            let shortcuts =
                crate::shortcuts::ShortcutRuntime::bootstrap(&settings.shortcut_overrides, cx);
            MapleApp {
                backend,
                screen: Screen::Chat(local.clone()),
                user_id: Some("user".into()),
                parked_chat: None,
                local_chat: Some(local),
                selected_host: None,
                remote_computers: [
                    (
                        "east".into(),
                        RemoteComputer {
                            name: "East".into(),
                            grant: [1; 16],
                            chat: Some(east),
                            attempt: ConnectionAttempt::Idle,
                        },
                    ),
                    (
                        "west".into(),
                        RemoteComputer {
                            name: "West".into(),
                            grant: [2; 16],
                            chat: Some(west),
                            attempt: ConnectionAttempt::Idle,
                        },
                    ),
                ]
                .into(),
                remote_inventory_loaded: true,
                next_connection_attempt: 0,
                requested_navigation: None,
                computers_sync_pending: false,
                remote_enabled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                store_resident: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                store_load_epoch: 0,
                store_state_event: 0,
                store_ready: true,
                store_id: None,
                store_notice: None,
                store_notice_is_error: false,
                seen_store_notice_operation: None,
                inline_password_completion: None,
                mode_change_notice: None,
                inline_mode_notice: None,
                password_settings_refresh_pending: false,
                password_settings_refreshing: false,
                persistence_status: Default::default(),
                persistence_retrying: false,
                #[cfg(feature = "proxy")]
                local_api_revision: 0,
                #[cfg(feature = "proxy")]
                local_api_host_epoch: 0,
                #[cfg(feature = "proxy")]
                local_api_refreshing: false,
                #[cfg(feature = "proxy")]
                local_api_refresh_again: false,
                pending_store_attention: Default::default(),
                store_attention_open: false,
                restore_window_geometry: false,
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                tray: None,
                remote_bridges: Default::default(),
                bulk_delete: None,
                next_bulk_delete_id: 0,
                settings,
                updater: crate::update::Controller::new(true),
                restart_prompt_pending: false,
                shortcuts,
                titlebar: cx.new(|_| TitleBar::new(ui::titlebar::WINDOW_TITLE)),
                plan_check: PlanCheck::default(),
                native_locale: None,
                native_messages: Default::default(),
            }
        })
    }

    fn password_settings_shell_locked(
        cx: &mut gpui::TestAppContext,
        busy: bool,
        settings: &parking_lot::ReentrantMutexGuard<'_, ()>,
    ) -> Entity<MapleApp> {
        let app = project_shell_locked(cx, settings);
        install_password_settings_shell(app, cx, busy)
    }

    pub(super) fn password_settings_shell_with_backend(
        cx: &mut gpui::TestAppContext,
        busy: bool,
        backend: Arc<AgentBackend>,
        settings: &parking_lot::ReentrantMutexGuard<'_, ()>,
    ) -> Entity<MapleApp> {
        let app = project_shell_with_backend(cx, backend, settings);
        install_password_settings_shell(app, cx, busy)
    }

    fn install_password_settings_shell(
        app: Entity<MapleApp>,
        cx: &mut gpui::TestAppContext,
        busy: bool,
    ) -> Entity<MapleApp> {
        let backend = app.read_with(cx, |app, _cx| app.backend.clone());
        let form = cx.new(|cx| {
            ui::store_gate::PasswordForm::new(
                backend.clone(),
                ui::store_gate::PasswordAction::Set,
                Vec::new(),
                cx,
            )
        });
        form.update(cx, |form, _| form.set_busy_for_test(busy));
        let settings = cx.new(|cx| {
            SettingsScreen::new(
                backend.clone(),
                backend.clone(),
                "user".into(),
                crate::settings::AppSettings::default(),
                crate::shortcuts::ShortcutSnapshot {
                    generation: 1,
                    rows: Vec::new(),
                    last_error: None,
                    compatibility_warning: None,
                },
                Section::Account,
                cx,
            )
        });
        settings.update(cx, |settings, _| {
            settings.set_password_form_for_test(Some(form))
        });
        app.update(cx, |app, _| {
            app.store_id = Some("original".into());
            app.screen = Screen::Settings(settings);
            app.parked_chat = app.local_chat.clone();
        });
        app
    }

    fn active_settings(
        app: &Entity<MapleApp>,
        cx: &mut gpui::TestAppContext,
    ) -> Entity<SettingsScreen> {
        app.read_with(cx, |app, _| match &app.screen {
            Screen::Settings(screen) => screen.clone(),
            _ => panic!("expected the active settings screen"),
        })
    }

    fn assert_chat_notification_policy(app: &MapleApp, details: bool, cx: &Context<MapleApp>) {
        let chats = app.local_chat.iter().chain(
            app.remote_computers
                .values()
                .filter_map(|computer| computer.chat.as_ref()),
        );
        let mut checked = 0;
        for chat in chats {
            assert_eq!(
                chat.read(cx).notification_preferences_for_test(),
                (true, details)
            );
            checked += 1;
        }
        assert_eq!(
            checked, 3,
            "local and both existing remote views must update"
        );
    }

    #[gpui::test]
    fn password_mode_refresh_updates_notifications_before_back_and_rejects_stale_mode(
        cx: &mut gpui::TestAppContext,
    ) {
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let app = project_shell_locked(cx, &settings);
        for (initial_password_mode, password_mode, opt_in) in [
            (false, true, false),
            (true, false, false),
            (false, true, true),
        ] {
            app.update(cx, |app, cx| {
                app.apply_refreshed_password_settings(
                    crate::settings::AppSettings {
                        desktop_notifications: true,
                        store_password_mode: initial_password_mode,
                        password_notification_details: opt_in,
                        ..Default::default()
                    },
                    cx,
                );
                app.show_settings(Section::Account, cx);
            });
            let screen = active_settings(&app, cx);
            let stale_close = screen.read_with(cx, |screen, _| screen.settings_snapshot());
            app.update(cx, |app, cx| {
                let mut refreshed = app.settings.clone();
                refreshed.store_password_mode = password_mode;
                app.apply_refreshed_password_settings(refreshed, cx);
                let snapshot = screen.read(cx).settings_snapshot();
                assert_eq!(snapshot.store_password_mode, password_mode);
                assert_eq!(snapshot.password_notification_details, opt_in);
                assert_chat_notification_policy(app, !password_mode || opt_in, cx);
            });
            // Exercise the real SettingsClosed subscription with a snapshot
            // captured before the authoritative mode changed.
            screen.update(cx, |_, cx| cx.emit(SettingsClosed(stale_close)));
            cx.run_until_parked();
            app.update(cx, |app, cx| {
                assert!(matches!(app.screen, Screen::Chat(_)));
                assert_eq!(app.settings.store_password_mode, password_mode);
                assert_eq!(app.settings.password_notification_details, opt_in);
                assert_chat_notification_policy(app, !password_mode || opt_in, cx);
            });
        }
    }

    #[gpui::test]
    fn a_free_reading_holds_every_screen_until_a_paid_one(cx: &mut gpui::TestAppContext) {
        use crate::billing::PlanAccess;
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let app = project_shell_locked(cx, &settings);
        app.update(cx, |app, cx| {
            // No reading never blocks.
            app.apply_plan_reading(PlanAccess::Unknown, false, false, cx);
            assert!(matches!(app.screen, Screen::Chat(_)));
            app.show_settings(Section::General, cx);
            app.apply_plan_reading(PlanAccess::Blocked, false, false, cx);
            let Screen::PlanGate(gate) = &app.screen else {
                panic!("a Free reading must gate the account");
            };
            assert_eq!(gate.read(cx).guest_account_id(), None);
            assert!(app.parked_chat.is_none());
            // A notification click, a connected computer and Settings all
            // stay behind the gate.
            for computer in [None, Some("east".to_string())] {
                app.navigate(
                    Navigate {
                        computer,
                        destination: Destination::Overview,
                    },
                    cx,
                );
            }
            app.show_settings(Section::General, cx);
            assert!(matches!(app.screen, Screen::PlanGate(_)));
            // A failed re-check keeps the gate; a paid reading opens the
            // local chat.
            app.apply_plan_reading(PlanAccess::Unknown, false, true, cx);
            assert!(matches!(app.screen, Screen::PlanGate(_)));
            app.apply_plan_reading(PlanAccess::Allowed, false, false, cx);
            let local = app.local_chat.clone().unwrap().entity_id();
            assert!(matches!(&app.screen, Screen::Chat(chat) if chat.entity_id() == local));
        });
    }

    #[gpui::test]
    fn returning_to_the_window_rereads_only_a_gated_or_stale_plan(cx: &mut gpui::TestAppContext) {
        struct Host(Entity<MapleApp>);
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let app = project_shell_locked(cx, &settings);
        let (_, cx) = cx.add_window_view(|_, _| Host(app.clone()));
        cx.run_until_parked();
        let return_to_window = |answered: bool, cx: &mut gpui::VisualTestContext| {
            let before = app.update(cx, |app, _| {
                // The previous reading has answered, just now.
                app.plan_check.pending = false;
                app.plan_check.answered_at = answered.then(std::time::Instant::now);
                app.plan_check.seq
            });
            cx.deactivate_window();
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            app.read_with(cx, |app, _| app.plan_check.seq) > before
        };
        // A fresh reading for an open app is not re-read on every return.
        assert!(!return_to_window(true, cx));
        assert!(return_to_window(false, cx));
        app.update(cx, |app, cx| {
            app.apply_plan_reading(crate::billing::PlanAccess::Blocked, false, false, cx)
        });
        // With the gate up, the user may have just paid on the website.
        assert!(return_to_window(true, cx));
    }

    /// Settings and back brings the chat's sidebar back with its task rows.
    /// The screen fade covers the whole window, so a regression there would
    /// show as a sidebar whose rows never return.
    #[gpui::test]
    fn settings_and_back_keeps_the_sidebar_task_rows(cx: &mut gpui::TestAppContext) {
        struct Host(Entity<MapleApp>);
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let app = project_shell_locked(cx, &settings);
        let chat = app.read_with(cx, |app, _| app.local_chat.clone().expect("local chat"));
        chat.update(cx, |chat, cx| {
            chat.seed_sessions_for_test(
                vec![maple_agent::agent::AgentSessionSummary {
                    web_enabled: true,
                    permission_mode: Default::default(),
                    state: maple_agent::agent::AgentTaskState::Active,
                    acp: false,
                    id: "s1".into(),
                    title: "First task".into(),
                    project_root: "/same/project".into(),
                    created_ms: 0,
                    updated_ms: 0,
                    message_count: 1,
                    model: None,
                    thinking_level: None,
                    config_revision: None,
                }],
                cx,
            )
        });
        let (_, cx) = cx.add_window_view(|_, _| Host(app.clone()));
        cx.simulate_resize(size(px(1100.), px(850.)));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("session-s1").is_some(),
            "the task row shows"
        );

        app.update(cx, |app, cx| app.show_settings(Section::General, cx));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("session-s1").is_none(),
            "Settings replaces the chat"
        );
        let snapshot = app.read_with(cx, |app, cx| match &app.screen {
            Screen::Settings(screen) => screen.read(cx).settings_snapshot(),
            _ => panic!("expected Settings"),
        });
        let start = std::time::Instant::now();
        ui::motion::set_test_now(Some(start));
        app.update(cx, |app, cx| app.close_settings(snapshot, cx));
        cx.run_until_parked();
        // Let the screen fade and anything the sidebar eases settle.
        for step in 1..=4 {
            ui::motion::set_test_now(Some(start + ui::motion::PANEL.settle * step));
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
            });
            cx.run_until_parked();
        }
        // A cached view replays its last paint without recording debug
        // bounds, so draw every view afresh before looking for the row.
        cx.update(|_, cx| cx.refresh_windows());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("session-s1").is_some(),
            "the task row is back after Settings"
        );
        ui::motion::set_test_now(None);
    }

    #[gpui::test]
    fn a_free_guest_gets_its_account_id_in_the_gate(cx: &mut gpui::TestAppContext) {
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let app = project_shell_locked(cx, &settings);
        app.update(cx, |app, cx| {
            app.apply_plan_reading(crate::billing::PlanAccess::Blocked, true, false, cx);
            let Screen::PlanGate(gate) = &app.screen else {
                panic!("a Free guest must be gated");
            };
            assert_eq!(gate.read(cx).guest_account_id(), Some("user"));
            // Signed out, a late reading has no account to gate.
            app.show_login(cx);
            app.apply_plan_reading(crate::billing::PlanAccess::Blocked, true, false, cx);
            assert!(matches!(app.screen, Screen::Login(_)));
        });
    }

    #[gpui::test]
    fn retired_settings_events_cannot_replace_the_active_screen_or_notification_mode(
        cx: &mut gpui::TestAppContext,
    ) {
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let app = project_shell_locked(cx, &settings);
        app.update(cx, |app, cx| {
            app.settings.store_password_mode = false;
            app.settings.desktop_notifications = true;
            app.show_settings(Section::General, cx);
        });
        let retired = active_settings(&app, cx);
        let stale = retired.read_with(cx, |screen, _| screen.settings_snapshot());
        retired.update(cx, |_, cx| cx.emit(SettingsClosed(stale.clone())));
        cx.run_until_parked();
        app.update(cx, |app, cx| {
            app.show_settings(Section::Account, cx);
            let mut refreshed = app.settings.clone();
            refreshed.store_password_mode = true;
            app.apply_refreshed_password_settings(refreshed, cx);
        });
        let current = active_settings(&app, cx);
        retired.update(cx, |_, cx| cx.emit(SettingsClosed(stale)));
        cx.run_until_parked();
        app.update(cx, |app, cx| {
            assert!(app.is_current_settings_screen(&current));
            assert!(app.settings.store_password_mode);
            assert_chat_notification_policy(app, false, cx);
        });
    }

    #[gpui::test]
    fn operation_notices_never_insert_rows_above_the_active_page(cx: &mut gpui::TestAppContext) {
        struct AppHost(Entity<MapleApp>);
        impl Render for AppHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }
        let app = project_shell(cx);
        let (_host, cx) = cx.add_window_view(|window, _cx| {
            window.activate_window();
            AppHost(app.clone())
        });
        cx.simulate_resize(size(px(1100.), px(850.)));
        cx.run_until_parked();
        let original = cx.debug_bounds("maple-page").expect("active page");
        app.update(cx, |app, cx| {
            app.store_notice = Some("Maple local data is ready.".into());
            app.mode_change_notice = Some(ModeChangeNotice {
                store_id: "fixture".into(),
                notice_id: "change".into(),
                message: "Encryption is on.".into(),
                kind: None,
                at_ms: None,
            });
            app.persistence_status.failure = Some(maple_agent::store::PersistenceFailure {
                store_id: Some("fixture".into()),
                revision: 1,
                reason: maple_agent::store::PersistenceFailureReason::DiskFull,
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("maple-page"), Some(original));
    }

    /// Settings opens in the task screen's frame. With the task sidebar
    /// open, its content takes the task content's place on the canvas, its
    /// title the wordmark's row, and Back the sidebar toggle's place beside
    /// the traffic lights (without them, Back leads the title's row). (From
    /// the collapsed rail, Settings still opens with its full column.)
    #[gpui::test]
    fn settings_opens_in_the_task_screens_frame(cx: &mut gpui::TestAppContext) {
        struct AppHost(Entity<MapleApp>);
        impl Render for AppHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }
        let app = project_shell(cx);
        let (_host, cx) = cx.add_window_view(|_, _| AppHost(app.clone()));
        cx.simulate_resize(size(px(1100.), px(850.)));
        cx.run_until_parked();
        let task_content = cx.debug_bounds("task-content").expect("task content");
        let toggle = cx
            .debug_bounds("header-sidebar-toggle")
            .expect("sidebar toggle");
        let wordmark = cx.debug_bounds("sidebar-wordmark").expect("wordmark");

        app.update(cx, |app, cx| app.show_settings(Section::General, cx));
        cx.run_until_parked();
        let content = cx
            .debug_bounds("settings-content")
            .expect("settings content");
        let title = cx.debug_bounds("settings-title").expect("settings title");
        let back = cx.debug_bounds("settings-back").expect("back");
        assert_eq!(content, task_content);
        assert_eq!(title.center().y, wordmark.center().y);
        if crate::ui::titlebar::TRANSPARENT_TITLEBAR {
            assert_eq!(back, toggle);
        } else {
            assert_eq!(back.center().y, title.center().y);
            assert!(back.right() < title.left());
        }
    }

    #[gpui::test]
    fn unhandled_attention_waits_for_a_live_window_and_uses_a_dialog(
        cx: &mut gpui::TestAppContext,
    ) {
        struct AppHost(Entity<MapleApp>);
        impl Render for AppHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }
        let app = project_shell(cx);
        app.update(cx, |app, cx| {
            let status = serde_json::from_value(serde_json::json!({
                "state":{"state":"open"}, "mode":"password", "store_id":"fixture",
                "completion_notice":{"operation_id":"pending-sync", "message":"Keep both passwords until synchronization finishes.",
                    "is_error":false,"requires_attention":true}
            })).unwrap();
            app.apply_store_completion_notice(&status, cx);
            app.present_store_attention(
                "Recent changes could not be saved.".into(),
                StoreAttentionKind::Persistence, true, cx,
            );
            app.present_store_attention(
                "The disk is full. Keep Maple open and retry saving.".into(),
                StoreAttentionKind::Persistence, true, cx,
            );
            assert_eq!(app.pending_store_attention.len(), 2);
            assert!(!app.store_attention_open);
        });
        // No window is open yet, so the queued warnings wait.
        assert!(cx.windows().is_empty());
        let (_host, cx) = cx.add_window_view(|_, _| AppHost(app.clone()));
        cx.run_until_parked();
        // The completion notice is a plain attention dialog: one OK pill.
        let mut dialog = native_dialog_window(cx);
        dialog.update(|window, cx| {
            let dialog = window.root::<NativeDialog>().flatten().unwrap();
            let dialog = dialog.read(cx);
            assert_eq!(dialog.headline.as_ref(), "Local data needs attention");
            assert!(dialog.body.as_ref().contains("both passwords"));
        });
        dialog.simulate_keystrokes("enter");
        cx.run_until_parked();
        // The save failure is next, with calm-first pills.
        let mut dialog = native_dialog_window(cx);
        dialog.update(|window, cx| {
            let dialog = window.root::<NativeDialog>().flatten().unwrap();
            let dialog = dialog.read(cx);
            assert_eq!(dialog.headline.as_ref(), "Maple couldn't save local data");
            assert!(dialog.body.as_ref().contains("disk is full"));
        });
        // Enter answers the focused calm pill: keep viewing.
        dialog.simulate_keystrokes("enter");
        cx.run_until_parked();
        app.update(cx, |app, _| {
            assert!(app.pending_store_attention.is_empty());
            assert!(!app.store_attention_open);
        });
    }

    #[gpui::test]
    fn live_save_failures_reach_the_local_composer_after_returning_to_chat(
        cx: &mut gpui::TestAppContext,
    ) {
        struct AppHost(Entity<MapleApp>);
        impl Render for AppHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }
        let app = project_shell(cx);
        app.update(cx, |app, _| app.store_id = Some("fixture".into()));
        let (_host, cx) = cx.add_window_view(|_, _| AppHost(app.clone()));
        cx.simulate_resize(size(px(1100.), px(850.)));
        cx.run_until_parked();
        app.update(cx, |app, cx| {
            app.handle_service_events(
                vec![
                    maple_agent::agent::AgentServiceEvent::PersistenceFailureChanged {
                        status: maple_agent::store::PersistenceStatus {
                            store_id: Some("fixture".into()),
                            revision: 1,
                            failure: Some(maple_agent::store::PersistenceFailure {
                                store_id: Some("fixture".into()),
                                revision: 1,
                                reason: maple_agent::store::PersistenceFailureReason::DiskFull,
                            }),
                        },
                    },
                ],
                cx,
            );
        });
        cx.run_until_parked();
        // The failure opens a dialog; Enter answers the focused calm pill
        // (keep viewing), which returns to the chat banner.
        let mut dialog = native_dialog_window(cx);
        dialog.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-persistence-feedback").is_some());
        assert!(cx.debug_bounds("retry-local-store-persistence").is_some());
        app.update(cx, |app, cx| {
            app.handle_service_events(
                vec![
                    maple_agent::agent::AgentServiceEvent::PersistenceFailureChanged {
                        status: maple_agent::store::PersistenceStatus {
                            store_id: Some("fixture".into()),
                            revision: 2,
                            failure: None,
                        },
                    },
                ],
                cx,
            );
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-persistence-feedback").is_none());
    }

    #[gpui::test]
    fn verified_maintenance_and_open_keep_the_busy_settings_form(cx: &mut gpui::TestAppContext) {
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let app = password_settings_shell_locked(cx, true, &settings);
        app.update(cx, |app, cx| {
            let epoch = app.store_load_epoch;
            app.show_store_state(maple_agent::store::StoreState::Maintenance, cx);
            assert!(matches!(app.screen, Screen::Settings(_)));
            assert_eq!(app.store_load_epoch, epoch);
            app.show_store_state(maple_agent::store::StoreState::Open, cx);
            assert!(matches!(app.screen, Screen::Settings(_)));
        });
        cx.run_until_parked();
    }

    /// The theme this test app wears; other tests share the process-wide
    /// palette, but not this app's global.
    fn look(cx: &App) -> Option<ui::theme::Preference> {
        cx.try_global::<ui::theme::GlobalTheme>()
            .map(|theme| theme.preference)
    }

    #[gpui::test]
    fn maintenance_keeps_the_theme_and_a_lock_resets_it(cx: &mut gpui::TestAppContext) {
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = ui::theme::TestThemeGuard::acquire();
        let app = project_shell_locked(cx, &settings);
        let dark = ui::theme::Preference::Dark;
        app.update(cx, |app, cx| {
            ui::theme::apply_preference(dark, cx);
            app.settings.theme = dark.as_str().into();
            let epoch = app.store_load_epoch;
            app.show_store_state(maple_agent::store::StoreState::Maintenance, cx);
            // The open store's UI is still cleared.
            assert!(app.store_load_epoch > epoch);
            assert!(matches!(app.screen, Screen::StoreGate(_)));
            assert!(app.user_id.is_none());
            assert_eq!(look(cx), Some(dark));
            // A repeated Maintenance, or one at startup, has only default
            // settings to go on.
            app.show_store_state(maple_agent::store::StoreState::Maintenance, cx);
            assert_eq!(look(cx), Some(dark), "a second Maintenance keeps it");
            app.show_store_state(maple_agent::store::StoreState::Locked, cx);
            assert_eq!(look(cx), Some(standard_look()));
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_replaced_store_drops_its_theme_even_in_maintenance(cx: &mut gpui::TestAppContext) {
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = ui::theme::TestThemeGuard::acquire();
        let app = project_shell_locked(cx, &settings);
        let status: DesktopStoreStatus = serde_json::from_value(serde_json::json!({
            "state": {"state": "maintenance"},
            "mode": "plain",
            "setup_operation_id": null,
            "store_id": "replacement",
        }))
        .expect("status fixture");
        app.update(cx, |app, cx| {
            ui::theme::apply_preference(ui::theme::Preference::Dark, cx);
            app.store_id = Some("original".into());
            app.apply_store_completion_notice(&status, cx);
            assert!(matches!(app.screen, Screen::StoreGate(_)));
            assert_eq!(look(cx), Some(standard_look()));
        });
        cx.run_until_parked();
    }

    /// Maintenance keeps the saved look on screen, never a preview, and a
    /// lock goes back to Standard Maple.
    #[gpui::test]
    fn maintenance_keeps_the_saved_look_not_a_preview(cx: &mut gpui::TestAppContext) {
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = ui::theme::TestThemeGuard::acquire();
        let app = project_shell_locked(cx, &settings);
        let steel = ui::theme::Preference::Steel;
        cx.update(|cx| ui::theme::apply_preference(steel, cx));
        app.update(cx, |app, cx| {
            app.settings.theme = steel.as_str().into();
            // A preview on screen is not what Maintenance keeps.
            ui::theme::preview(ui::theme::Preference::Olive, cx);
            let epoch = app.store_load_epoch;
            app.show_store_state(maple_agent::store::StoreState::Maintenance, cx);
            // Store handling is unchanged: the open store's UI is cleared.
            assert!(app.store_load_epoch > epoch);
            assert!(matches!(app.screen, Screen::StoreGate(_)));
            assert!(app.user_id.is_none());
            assert_eq!(
                ui::theme::preference(),
                steel,
                "the saved look, not the preview"
            );
            assert!(!ui::theme::previewing());
            // The host replays Maintenance; the settings are placeholders
            // now, and the look stays.
            app.show_store_state(maple_agent::store::StoreState::Maintenance, cx);
            assert_eq!(
                ui::theme::preference(),
                steel,
                "a second Maintenance keeps it"
            );
            app.show_store_state(maple_agent::store::StoreState::Locked, cx);
            assert_eq!(ui::theme::preference(), standard_look());
        });
        cx.run_until_parked();
    }

    /// The app wearing `saved` as a `tier` plan allows it, with Settings
    /// open on Appearance.
    fn theme_shell(
        cx: &mut gpui::TestAppContext,
        settings: &parking_lot::ReentrantMutexGuard<'_, ()>,
        saved: ui::theme::Preference,
        tier: crate::billing::PlanTier,
    ) -> (Entity<MapleApp>, Entity<SettingsScreen>) {
        crate::settings::install_test_settings(crate::settings::AppSettings {
            theme: saved.as_str().into(),
            ..Default::default()
        });
        let app = project_shell_locked(cx, settings);
        app.update(cx, |app, cx| {
            app.settings.theme = saved.as_str().into();
            let user = app.user_id.clone();
            app.plan_check
                .take(crate::billing::PlanReading::now(Some(tier)), user);
            ui::theme::apply_preference(app.wearable_theme(), cx);
            app.show_settings(Section::Appearance, cx);
        });
        let screen = active_settings(&app, cx);
        (app, screen)
    }

    fn back(screen: &Entity<SettingsScreen>, cx: &mut gpui::TestAppContext) {
        let snapshot = screen.read_with(cx, |screen, _| screen.settings_snapshot());
        screen.update(cx, |_, cx| cx.emit(SettingsClosed(snapshot)));
        cx.run_until_parked();
    }

    /// Settings opens on the plan the app last read and hands back the one
    /// it read itself: a Steel chosen after upgrading in Settings stays on
    /// after Back though the app's own reading still said Pro.
    #[gpui::test]
    fn back_keeps_a_finish_chosen_after_upgrading_in_settings(cx: &mut gpui::TestAppContext) {
        use crate::billing::PlanTier;
        use ui::theme::Preference;
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = ui::theme::TestThemeGuard::acquire();
        let (app, screen) = theme_shell(cx, &settings, Preference::Dark, PlanTier::Pro);
        let steel = Preference::Steel;
        screen.update(cx, |screen, cx| {
            assert_eq!(
                screen.plan_tier(),
                Some(PlanTier::Pro),
                "opens on the app's reading"
            );
            // Billing in Settings reads Max: the account just upgraded.
            screen.take_plan_reading(Some(PlanTier::Max), cx);
            screen.choose_finish(Preference::Steel, cx);
        });
        assert_eq!(cx.update(|_| ui::theme::preference()), steel);
        back(&screen, cx);
        app.update(cx, |app, _| {
            assert!(matches!(app.screen, Screen::Chat(_)));
            assert_eq!(app.settings.theme, "steel");
            assert_eq!(
                app.plan_check.tier,
                Some(PlanTier::Max),
                "the app takes the newer reading"
            );
        });
        assert_eq!(
            cx.update(|_| ui::theme::preference()),
            steel,
            "Back keeps the finish rather than wearing Auto for the old reading"
        );
        crate::settings::discard_decrypted_cache();
    }

    /// Plan answers are ordered by when their request started, the app's and
    /// Settings' together: a failed recheck, or the app's older request
    /// answering late, never undoes Settings' newer Max reading, in Settings
    /// or after Back.
    #[gpui::test]
    fn an_older_or_failed_plan_answer_never_undoes_a_newer_one(cx: &mut gpui::TestAppContext) {
        use crate::billing::{PlanReading, PlanTier};
        use ui::theme::Preference;
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = ui::theme::TestThemeGuard::acquire();
        let steel = Preference::Steel;
        let (app, screen) = theme_shell(cx, &settings, Preference::Dark, PlanTier::Pro);
        // The app asks; Settings asks after it and hears Max first.
        let older = PlanReading::ask();
        screen.update(cx, |screen, cx| {
            screen.take_plan_answer(PlanReading::now(Some(PlanTier::Max)), cx);
            screen.choose_theme(steel, cx);
        });
        assert_eq!(cx.update(|_| ui::theme::preference()), steel);
        app.update(cx, |app, cx| {
            app.take_plan_answer(PlanReading::now(None), cx);
            app.take_plan_answer(
                PlanReading {
                    tier: Some(PlanTier::Pro),
                    asked: older,
                },
                cx,
            );
        });
        assert_eq!(
            screen.read_with(cx, |screen, _| screen.plan_tier()),
            Some(PlanTier::Max)
        );
        assert_eq!(
            cx.update(|_| ui::theme::preference()),
            steel,
            "Settings keeps Steel on"
        );
        back(&screen, cx);
        app.update(cx, |app, _| {
            assert_eq!(app.plan_check.tier, Some(PlanTier::Max));
        });
        assert_eq!(
            cx.update(|_| ui::theme::preference()),
            steel,
            "and so does the app after Back"
        );
        crate::settings::discard_decrypted_cache();
    }

    /// A store that opens as another account starts without the plan read
    /// for the last one; the same account keeps it. The same store
    /// reopening keeps it through the chat opening again, a failed read and
    /// Settings' Back, so a Pro plan wears Auto for the saved Steel all the
    /// way, never the Steel an unknown plan would. A store that replaced
    /// this one starts without it, as Steel until its plan answers.
    #[gpui::test]
    fn a_plan_read_for_one_account_is_not_another_s(cx: &mut gpui::TestAppContext) {
        use crate::billing::{PlanReading, PlanTier};
        use ui::theme::Preference;
        let _locale = ui::i18n::TestLocalizationGuard::enable();
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = ui::theme::TestThemeGuard::acquire();
        let steel = Preference::Steel;
        let (app, screen) = theme_shell(cx, &settings, steel, PlanTier::Pro);
        back(&screen, cx);
        app.update(cx, |app, _| {
            let pro = PlanReading::now(Some(PlanTier::Pro));
            app.plan_check.take(pro, Some("someone else".into()));
            app.keep_plan_for(Some("user".into()));
            assert_eq!(app.plan_check.tier, None);
            app.plan_check.take(pro, Some("user".into()));
            app.keep_plan_for(Some("user".into()));
            assert_eq!(app.plan_check.tier, Some(PlanTier::Pro));
        });

        // The same store opens again for the same account, as the store's
        // hydration does it, and the chat opens again.
        app.update(cx, |app, cx| {
            app.adopt_store_id(Some("store".into()));
            app.adopt_store_id(Some("store".into()));
            app.keep_plan_for(Some("user".into()));
            assert_eq!(
                app.plan_check.tier,
                Some(PlanTier::Pro),
                "the store reopens"
            );
            ui::theme::apply_preference(app.wearable_theme(), cx);
            app.open_chat("user".into(), cx);
            assert_eq!(app.plan_check.tier, Some(PlanTier::Pro), "the chat reopens");
            // Billing cannot be reached.
            app.take_plan_answer(PlanReading::now(None), cx);
            assert_eq!(app.plan_check.tier, Some(PlanTier::Pro), "a read fails");
        });
        assert_eq!(cx.update(|_| ui::theme::preference()), Preference::System);
        app.update(cx, |app, cx| app.show_settings(Section::Appearance, cx));
        let screen = active_settings(&app, cx);
        screen.update(cx, |screen, cx| {
            assert_eq!(screen.plan_tier(), Some(PlanTier::Pro));
            assert_eq!(screen.shown_theme(), Preference::System);
            // Settings' own read fails too.
            screen.take_plan_answer(PlanReading::now(None), cx);
        });
        back(&screen, cx);
        app.update(cx, |app, _| {
            assert_eq!(app.settings.theme, "steel", "Steel stays saved");
            assert_eq!(app.plan_check.tier, Some(PlanTier::Pro));
        });
        assert_eq!(
            cx.update(|_| ui::theme::preference()),
            Preference::System,
            "Back keeps Auto for the Pro plan"
        );

        // A store that replaced this one, even for the same account, does
        // not inherit its plan.
        app.update(cx, |app, cx| {
            app.adopt_store_id(Some("replacement".into()));
            assert_eq!(app.plan_check.tier, None);
            app.keep_plan_for(Some("user".into()));
            ui::theme::apply_preference(app.wearable_theme(), cx);
            app.open_chat("user".into(), cx);
            assert_eq!(app.plan_check.tier, None);
        });
        assert_eq!(cx.update(|_| ui::theme::preference()), steel);
        crate::settings::discard_decrypted_cache();
    }

    /// A downgrade read in Settings wears Auto there and after Back, keeps
    /// Steel saved, and a re-upgrade read in a fresh Settings wears Steel
    /// again.
    #[gpui::test]
    fn a_downgrade_in_settings_wears_auto_until_the_plan_returns(cx: &mut gpui::TestAppContext) {
        use crate::billing::PlanTier;
        use ui::theme::Preference;
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = ui::theme::TestThemeGuard::acquire();
        let steel = Preference::Steel;
        let (app, screen) = theme_shell(cx, &settings, steel, PlanTier::Max);
        assert_eq!(cx.update(|_| ui::theme::preference()), steel);
        screen.update(cx, |screen, cx| {
            screen.take_plan_reading(Some(PlanTier::Pro), cx)
        });
        assert_eq!(
            cx.update(|_| ui::theme::preference()),
            Preference::System,
            "Settings wears Auto for the downgrade"
        );
        back(&screen, cx);
        app.update(cx, |app, _| {
            assert_eq!(app.settings.theme, "steel", "Steel stays saved")
        });
        assert_eq!(
            cx.update(|_| ui::theme::preference()),
            Preference::System,
            "and Back keeps Auto on"
        );

        // A fresh Settings starts on the downgrade, then reads the plan back.
        app.update(cx, |app, cx| app.show_settings(Section::Appearance, cx));
        let screen = active_settings(&app, cx);
        assert_eq!(
            screen.read_with(cx, |screen, _| screen.plan_tier()),
            Some(PlanTier::Pro)
        );
        screen.update(cx, |screen, cx| {
            screen.take_plan_reading(Some(PlanTier::Max), cx)
        });
        assert_eq!(
            cx.update(|_| ui::theme::preference()),
            steel,
            "the re-upgrade wears Steel again"
        );
        back(&screen, cx);
        assert_eq!(cx.update(|_| ui::theme::preference()), steel);
        crate::settings::discard_decrypted_cache();
    }

    /// Leaving Settings for a notification, signing out or Maintenance
    /// ends a preview and puts back the look Settings just saved, as the
    /// plan allows it, never the app's older copy.
    #[gpui::test]
    fn every_way_out_of_settings_wears_its_newest_save(cx: &mut gpui::TestAppContext) {
        use crate::billing::PlanTier;
        use ui::theme::Preference;
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = ui::theme::TestThemeGuard::acquire();
        let dracula = Preference::Dracula;
        type Leave = fn(&mut MapleApp, &mut Context<MapleApp>);
        let exits: [(&str, Leave); 3] = [
            ("a notification", |app, cx| {
                app.navigate(
                    Navigate {
                        computer: None,
                        destination: Destination::Overview,
                    },
                    cx,
                )
            }),
            ("signing out", |app, cx| app.show_login(cx)),
            ("Maintenance", |app, cx| {
                app.show_store_state(maple_agent::store::StoreState::Maintenance, cx)
            }),
        ];
        for (exit, leave) in exits {
            let (app, screen) = theme_shell(cx, &settings, Preference::Dark, PlanTier::Pro);
            screen.update(cx, |screen, cx| {
                // Dracula is saved in Settings, then Steel tried on.
                screen.choose_theme(dracula, cx);
                screen.choose_finish(Preference::Steel, cx);
            });
            assert!(
                cx.update(|_| ui::theme::previewing()),
                "{exit}: Steel is previewed"
            );
            app.update(cx, leave);
            assert!(
                !app.read_with(cx, |app, _| matches!(app.screen, Screen::Settings(_))),
                "{exit}: Settings is gone"
            );
            assert!(
                !cx.update(|_| ui::theme::previewing()),
                "{exit}: the preview ends"
            );
            assert_eq!(
                cx.update(|_| ui::theme::preference()),
                dracula,
                "{exit}: the fresh save is worn, not the app's older Graphite"
            );
            crate::settings::discard_decrypted_cache();
        }

        // Signing out of a downgraded account keeps Auto for its saved
        // Steel on Login, rather than Steel for a plan no longer known.
        let steel = Preference::Steel;
        let (app, screen) = theme_shell(cx, &settings, steel, PlanTier::Pro);
        screen.update(cx, |screen, cx| screen.choose_finish(Preference::Olive, cx));
        app.update(cx, |app, cx| app.show_login(cx));
        cx.run_until_parked();
        assert_eq!(cx.update(|_| ui::theme::preference()), Preference::System);
        assert!(!cx.update(|_| ui::theme::previewing()));

        // Signing back in to the same account keeps its plan, and Auto, until
        // a reading says Max: then Steel comes back.
        app.update(cx, |app, cx| {
            app.open_chat("user".into(), cx);
            assert_eq!(app.plan_check.tier, Some(PlanTier::Pro));
        });
        assert_eq!(cx.update(|_| ui::theme::preference()), Preference::System);
        app.update(cx, |app, cx| {
            app.take_plan_answer(crate::billing::PlanReading::now(Some(PlanTier::Max)), cx);
        });
        assert_eq!(
            cx.update(|_| ui::theme::preference()),
            steel,
            "the plan's return brings the finish back"
        );
        crate::settings::discard_decrypted_cache();
    }

    /// Another account signing in after a downgraded one starts without its
    /// plan: it wears the saved Steel, which a failed or unnamed reading
    /// leaves on, as for any plan not known.
    #[gpui::test]
    fn another_account_wears_the_saved_look_until_its_plan_is_known(cx: &mut gpui::TestAppContext) {
        use crate::billing::{PlanReading, PlanTier};
        use ui::theme::Preference;
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = ui::theme::TestThemeGuard::acquire();
        let steel = Preference::Steel;
        let (app, _) = theme_shell(cx, &settings, steel, PlanTier::Pro);
        app.update(cx, |app, cx| app.show_login(cx));
        cx.run_until_parked();
        assert_eq!(cx.update(|_| ui::theme::preference()), Preference::System);
        app.update(cx, |app, cx| {
            app.open_chat("someone else".into(), cx);
            assert_eq!(app.plan_check.tier, None);
        });
        assert_eq!(
            cx.update(|_| ui::theme::preference()),
            steel,
            "an account whose plan is not known keeps the saved choice"
        );
        app.update(cx, |app, cx| {
            app.take_plan_answer(PlanReading::now(None), cx)
        });
        assert_eq!(cx.update(|_| ui::theme::preference()), steel);
        crate::settings::discard_decrypted_cache();
    }

    #[gpui::test]
    fn maintenance_after_form_completion_waits_for_authoritative_status(
        cx: &mut gpui::TestAppContext,
    ) {
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let app = password_settings_shell_locked(cx, false, &settings);
        app.update(cx, |app, cx| {
            app.handle_service_events(
                vec![maple_agent::agent::AgentServiceEvent::StoreStateChanged {
                    state: maple_agent::store::StoreState::Maintenance,
                }],
                cx,
            );
            assert!(matches!(app.screen, Screen::Settings(_)));
            assert!(app.password_settings_refresh_pending);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn replacement_generation_retires_busy_settings_and_parked_account_state(
        cx: &mut gpui::TestAppContext,
    ) {
        let _locale = ui::i18n::TestLocalizationGuard::enable();
        ui::i18n::apply_preference(None);
        let system_locale = ui::i18n::current_locale();
        let settings = crate::settings::SETTINGS_IO_LOCK.lock();
        let _theme = ui::theme::TestThemeGuard::acquire();
        let app = password_settings_shell_locked(cx, true, &settings);
        ui::i18n::apply_preference(Some(if system_locale == "es" { "en" } else { "es" }));
        app.update(cx, |app, cx| {
            let epoch = app.store_load_epoch;
            let max = crate::billing::PlanReading::now(Some(crate::billing::PlanTier::Max));
            app.plan_check.take(max, app.user_id.clone());
            let status = serde_json::from_value(serde_json::json!({"state":{"state":"locked"},"mode":"password","store_id":"replacement"})).unwrap();
            app.apply_store_completion_notice(&status, cx);
            assert!(matches!(app.screen, Screen::StoreGate(_)));
            assert!(app.store_load_epoch > epoch);
            assert!(app.user_id.is_none());
            assert!(app.parked_chat.is_none());
            assert_eq!(app.plan_check.tier, None, "the replaced account's plan goes");
            assert_eq!(ui::theme::preference(), standard_look());
            assert_eq!(ui::i18n::current_locale(), system_locale);
            // A replacement store can now hydrate its own saved preference.
            ui::i18n::initialize_saved_preference(Some("es"));
            assert_eq!(ui::i18n::current_locale(), "es");
            let replacement_epoch = app.store_load_epoch;
            app.apply_store_completion_notice(&status, cx);
            assert_eq!(app.store_load_epoch, replacement_epoch);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn stale_inline_acknowledgement_cannot_replace_a_newer_security_notice(
        cx: &mut gpui::TestAppContext,
    ) {
        let app = project_shell(cx);
        app.update(cx, |app, cx| {
            let old = ModeChangeNotice {
                store_id: "original".into(),
                notice_id: "old".into(),
                message: "Old change".into(),
                kind: None,
                at_ms: None,
            };
            let newer = ModeChangeNotice {
                notice_id: "newer".into(),
                message: "Newer change".into(),
                ..old.clone()
            };
            app.store_id = Some("original".into());
            app.inline_mode_notice = Some(old.clone());
            app.mode_change_notice = Some(newer.clone());
            app.finish_inline_mode_notice_ack(old, false, cx);
            assert_eq!(app.mode_change_notice, Some(newer));
            assert!(app.inline_mode_notice.is_none());
        });
    }

    fn task_summary(title: &str) -> maple_agent::agent::AgentSessionSummary {
        maple_agent::agent::AgentSessionSummary {
            id: "same-task".into(),
            title: title.into(),
            project_root: "/same/project".into(),
            created_ms: 1,
            updated_ms: 2,
            message_count: 1,
            model: None,
            thinking_level: None,
            web_enabled: true,
            permission_mode: Default::default(),
            state: maple_agent::agent::AgentTaskState::Active,
            acp: false,
            config_revision: None,
        }
    }

    fn task_attempt(app: &MapleApp, computer: Option<&str>) -> PendingTaskAction {
        let (owner, grant) = app.computer_owner(computer).unwrap();
        let Screen::Chat(source) = &app.screen else {
            panic!("chat fixture")
        };
        PendingTaskAction {
            request: TaskActionRequest {
                target: crate::settings::SidebarItemKey {
                    computer: computer.map(str::to_string),
                    id: "same-task".into(),
                },
                action: TaskAction::Rename("New title".into()),
            },
            account: "user".into(),
            owner: owner.entity_id(),
            grant,
            source: source.downgrade(),
        }
    }

    fn seed_task_owners(app: &MapleApp, cx: &mut Context<MapleApp>) {
        for (computer, title) in [
            (None, "Local task"),
            (Some("east"), "East task"),
            (Some("west"), "West task"),
        ] {
            let (owner, _) = app.computer_owner(computer).unwrap();
            owner.update(cx, |chat, cx| {
                chat.mark_navigation_ready_for_test();
                chat.apply_sidebar_task_action(
                    "same-task",
                    &TaskAction::Rename(title.into()),
                    Some(task_summary(title)),
                    cx,
                );
            });
        }
    }

    fn task_title(app: &MapleApp, computer: Option<&str>, cx: &App) -> String {
        let (owner, _) = app.computer_owner(computer).unwrap();
        owner
            .read(cx)
            .computer_snapshot("Fixture".into(), cx)
            .sessions
            .into_iter()
            .find(|session| session.id == "same-task")
            .unwrap()
            .title
    }

    #[gpui::test]
    fn task_action_results_route_duplicate_ids_without_navigation(cx: &mut gpui::TestAppContext) {
        let app = project_shell(cx);
        app.update(cx, |app, cx| {
            seed_task_owners(app, cx);
            let east = app.remote_computers["east"].chat.as_ref().unwrap().clone();
            let navigation = east.read(cx).navigation_generation();
            app.screen = Screen::Chat(east.clone());
            app.selected_host = Some("east".into());

            let pending = task_attempt(app, None);
            app.complete_task_action(pending, Ok(Some(task_summary("Renamed local"))), cx);
            assert_eq!(task_title(app, None, cx), "Renamed local");
            assert_eq!(task_title(app, Some("east"), cx), "East task");
            assert_eq!(task_title(app, Some("west"), cx), "West task");

            let pending = task_attempt(app, Some("west"));
            app.complete_task_action(pending, Ok(Some(task_summary("Renamed west"))), cx);
            assert_eq!(task_title(app, Some("west"), cx), "Renamed west");
            assert_eq!(task_title(app, None, cx), "Renamed local");
            assert_eq!(task_title(app, Some("east"), cx), "East task");
            assert!(matches!(&app.screen, Screen::Chat(chat)
                if chat.entity_id() == east.entity_id()
                    && chat.read(cx).navigation_generation() == navigation));
            assert_eq!(app.selected_host.as_deref(), Some("east"));
            assert!(app.requested_navigation.is_none());
        });
    }

    fn bulk_target(computer: Option<&str>, id: &str) -> crate::settings::SidebarItemKey {
        crate::settings::SidebarItemKey {
            computer: computer.map(str::to_owned),
            id: id.into(),
        }
    }

    fn bulk_attempt(
        app: &MapleApp,
        computer: Option<&str>,
        id: &str,
        batch_id: u64,
    ) -> bulk_delete::PendingBulkDeleteStep {
        let (owner, grant) = app.computer_owner(computer).unwrap();
        bulk_delete::PendingBulkDeleteStep {
            batch_id,
            target: bulk_target(computer, id),
            account: "user".into(),
            owner: owner.entity_id(),
            grant,
        }
    }

    fn task_exists(app: &MapleApp, computer: Option<&str>, id: &str, cx: &App) -> bool {
        let (owner, _) = app.computer_owner(computer).unwrap();
        owner
            .read(cx)
            .computer_snapshot("Fixture".into(), cx)
            .sessions
            .into_iter()
            .any(|session| session.id == id)
    }

    #[gpui::test]
    fn bulk_delete_serializes_each_computer_and_continues_after_a_refusal(
        cx: &mut gpui::TestAppContext,
    ) {
        let _pause = bulk_delete::pause_for_test();
        let app = project_shell(cx);
        app.update(cx, |app, cx| {
            seed_task_owners(app, cx);
            let (east, _) = app.computer_owner(Some("east")).unwrap();
            east.update(cx, |chat, cx| {
                let mut second = task_summary("East second");
                second.id = "east-second".into();
                chat.apply_sidebar_task_action(
                    "east-second",
                    &TaskAction::Rename(second.title.clone()),
                    Some(second),
                    cx,
                );
            });
            let source = app.local_chat.as_ref().unwrap().clone();
            let targets = vec![
                bulk_target(None, "same-task"),
                bulk_target(Some("east"), "same-task"),
                bulk_target(Some("east"), "east-second"),
                bulk_target(Some("west"), "same-task"),
                // Duplicate confirmation targets cannot schedule two deletes.
                bulk_target(Some("east"), "same-task"),
            ];
            app.bulk_task_delete(source.clone(), BulkTaskDeleteRequest { targets }, cx);
            assert_eq!(
                bulk_delete::take_requests_for_test(),
                vec![
                    bulk_target(None, "same-task"),
                    bulk_target(Some("east"), "same-task"),
                    bulk_target(Some("west"), "same-task"),
                ]
            );
            let batch_id = app.bulk_delete.as_ref().unwrap().id;
            let batch = app.bulk_delete.as_ref().unwrap();
            assert_eq!(batch.remaining, 4);
            assert_eq!(batch.in_flight.len(), 3);
            assert!(batch.in_flight.contains(&None));
            assert!(batch.in_flight.contains(&Some("east".into())));
            assert!(batch.in_flight.contains(&Some("west".into())));
            assert_eq!(batch.queues[&Some("east".into())].len(), 1);

            // A host refusal is one failed result, not the end of the batch.
            // East is idle before the second host request is admitted.
            let first = bulk_attempt(app, Some("east"), "same-task", batch_id);
            app.complete_bulk_delete_step(first, Err("Task is running".into()), cx);
            assert_eq!(
                bulk_delete::take_requests_for_test(),
                vec![bulk_target(Some("east"), "east-second")]
            );
            let batch = app.bulk_delete.as_ref().unwrap();
            assert_eq!(batch.failed, 1);
            assert_eq!(batch.deleted, 0);
            assert_eq!(batch.remaining, 3);
            assert!(batch.queues[&Some("east".into())].is_empty());
            assert!(batch.in_flight.contains(&Some("east".into())));

            let second = bulk_attempt(app, Some("east"), "east-second", batch_id);
            app.complete_bulk_delete_step(second, Ok(()), cx);
            let west = bulk_attempt(app, Some("west"), "same-task", batch_id);
            app.complete_bulk_delete_step(west, Ok(()), cx);
            let local = bulk_attempt(app, None, "same-task", batch_id);
            app.complete_bulk_delete_step(local, Ok(()), cx);
            assert!(app.bulk_delete.is_none());
            assert_eq!(task_title(app, Some("east"), cx), "East task");
            assert!(!task_exists(app, Some("east"), "east-second", cx));
            assert!(!task_exists(app, Some("west"), "same-task", cx));
            assert!(!task_exists(app, None, "same-task", cx));

            // A duplicate request never admitted another operation.
            app.bulk_task_delete(
                source,
                BulkTaskDeleteRequest {
                    targets: vec![bulk_target(Some("east"), "same-task")],
                },
                cx,
            );
            assert_eq!(
                bulk_delete::take_requests_for_test(),
                vec![bulk_target(Some("east"), "same-task")]
            );
        });
    }

    #[gpui::test]
    fn bulk_delete_finishes_each_hosts_open_task_last(cx: &mut gpui::TestAppContext) {
        let _pause = bulk_delete::pause_for_test();
        let app = project_shell(cx);
        app.update(cx, |app, cx| {
            seed_task_owners(app, cx);
            for (computer, other_id, title) in [
                (None, "local-next", "Local next"),
                (Some("east"), "east-next", "East next"),
            ] {
                let (owner, _) = app.computer_owner(computer).unwrap();
                owner.update(cx, |chat, cx| {
                    let mut other = task_summary(title);
                    other.id = other_id.into();
                    chat.apply_sidebar_task_action(
                        other_id,
                        &TaskAction::Rename(other.title.clone()),
                        Some(other),
                        cx,
                    );
                    chat.select_session("same-task", cx);
                });
                assert_eq!(
                    owner.read(cx).open_session_for_task_actions(),
                    Some("same-task")
                );
            }
            let source = app.local_chat.as_ref().unwrap().clone();
            app.bulk_task_delete(
                source,
                BulkTaskDeleteRequest {
                    targets: vec![
                        bulk_target(None, "local-next"),
                        bulk_target(None, "same-task"),
                        bulk_target(Some("east"), "east-next"),
                        bulk_target(Some("east"), "same-task"),
                    ],
                },
                cx,
            );
            // Neither queue makes its active task the first deletion. The
            // batches still progress independently on their two computers.
            assert_eq!(
                bulk_delete::take_requests_for_test(),
                vec![
                    bulk_target(None, "local-next"),
                    bulk_target(Some("east"), "east-next"),
                ]
            );
            let batch_id = app.bulk_delete.as_ref().unwrap().id;
            for (computer, other_id) in [(None, "local-next"), (Some("east"), "east-next")] {
                let first = bulk_attempt(app, computer, other_id, batch_id);
                app.complete_bulk_delete_step(first, Ok(()), cx);
                assert_eq!(
                    bulk_delete::take_requests_for_test(),
                    vec![bulk_target(computer, "same-task")]
                );
                let last = bulk_attempt(app, computer, "same-task", batch_id);
                app.complete_bulk_delete_step(last, Ok(()), cx);
                assert!(!task_exists(app, computer, "same-task", cx));
                assert!(!task_exists(app, computer, other_id, cx));
            }
            assert!(app.bulk_delete.is_none());
        });
    }

    #[gpui::test]
    fn bulk_delete_stops_a_computer_queue_when_its_grant_changes(cx: &mut gpui::TestAppContext) {
        let _pause = bulk_delete::pause_for_test();
        let app = project_shell(cx);
        app.update(cx, |app, cx| {
            seed_task_owners(app, cx);
            let (east, _) = app.computer_owner(Some("east")).unwrap();
            east.update(cx, |chat, cx| {
                let mut second = task_summary("East second");
                second.id = "east-second".into();
                chat.apply_sidebar_task_action(
                    "east-second",
                    &TaskAction::Rename(second.title.clone()),
                    Some(second),
                    cx,
                );
            });
            let source = app.local_chat.as_ref().unwrap().clone();
            app.bulk_task_delete(
                source,
                BulkTaskDeleteRequest {
                    targets: vec![
                        bulk_target(None, "same-task"),
                        bulk_target(Some("east"), "same-task"),
                        bulk_target(Some("east"), "east-second"),
                    ],
                },
                cx,
            );
            let batch_id = app.bulk_delete.as_ref().unwrap().id;
            let pending = bulk_attempt(app, Some("east"), "same-task", batch_id);
            assert_eq!(
                bulk_delete::take_requests_for_test(),
                vec![
                    bulk_target(None, "same-task"),
                    bulk_target(Some("east"), "same-task"),
                ]
            );
            app.remote_computers.get_mut("east").unwrap().grant = [9; 16];
            // A success from the retired grant neither mutates the new owner
            // nor lets East's second request resume under the replacement.
            app.complete_bulk_delete_step(pending, Ok(()), cx);
            let batch = app.bulk_delete.as_ref().unwrap();
            assert_eq!(batch.failed, 2);
            assert_eq!(batch.remaining, 1);
            assert!(!batch.queues.contains_key(&Some("east".into())));
            assert!(bulk_delete::take_requests_for_test().is_empty());
            assert!(task_exists(app, Some("east"), "same-task", cx));
            assert!(task_exists(app, Some("east"), "east-second", cx));

            let local = bulk_attempt(app, None, "same-task", batch_id);
            app.complete_bulk_delete_step(local, Ok(()), cx);
            assert!(app.bulk_delete.is_none());
            assert!(!task_exists(app, None, "same-task", cx));
            assert_eq!(app.next_connection_attempt, 0);
        });
    }

    #[gpui::test]
    fn bulk_delete_disconnected_computer_does_not_hold_other_hosts(cx: &mut gpui::TestAppContext) {
        let _pause = bulk_delete::pause_for_test();
        let app = project_shell(cx);
        app.update(cx, |app, cx| {
            seed_task_owners(app, cx);
            let (east, _) = app.computer_owner(Some("east")).unwrap();
            east.update(cx, |chat, cx| {
                let mut second = task_summary("East second");
                second.id = "east-second".into();
                chat.apply_sidebar_task_action(
                    "east-second",
                    &TaskAction::Rename(second.title.clone()),
                    Some(second),
                    cx,
                );
            });
            app.remote_computers.get_mut("east").unwrap().chat = None;
            let source = app.local_chat.as_ref().unwrap().clone();
            app.bulk_task_delete(
                source,
                BulkTaskDeleteRequest {
                    targets: vec![
                        bulk_target(None, "same-task"),
                        bulk_target(Some("east"), "same-task"),
                        bulk_target(Some("east"), "east-second"),
                        bulk_target(Some("west"), "same-task"),
                    ],
                },
                cx,
            );
            assert_eq!(
                bulk_delete::take_requests_for_test(),
                vec![
                    bulk_target(None, "same-task"),
                    bulk_target(Some("west"), "same-task"),
                ]
            );
            let batch_id = app.bulk_delete.as_ref().unwrap().id;
            let batch = app.bulk_delete.as_ref().unwrap();
            assert_eq!(batch.failed, 2);
            assert_eq!(batch.remaining, 2);
            assert!(!batch.in_flight.contains(&Some("east".into())));
            assert!(!batch.queues.contains_key(&Some("east".into())));
            assert_eq!(app.next_connection_attempt, 0);

            let local = bulk_attempt(app, None, "same-task", batch_id);
            app.complete_bulk_delete_step(local, Ok(()), cx);
            let west = bulk_attempt(app, Some("west"), "same-task", batch_id);
            app.complete_bulk_delete_step(west, Ok(()), cx);
            assert!(app.bulk_delete.is_none());
            assert_eq!(
                east.read(cx)
                    .computer_snapshot("East".into(), cx)
                    .sessions
                    .len(),
                2
            );
            assert!(!task_exists(app, None, "same-task", cx));
            assert!(!task_exists(app, Some("west"), "same-task", cx));
        });
    }

    #[gpui::test]
    fn bulk_delete_account_replacement_cancels_all_queued_work(cx: &mut gpui::TestAppContext) {
        let _pause = bulk_delete::pause_for_test();
        let app = project_shell(cx);
        app.update(cx, |app, cx| {
            seed_task_owners(app, cx);
            let (east, _) = app.computer_owner(Some("east")).unwrap();
            east.update(cx, |chat, cx| {
                let mut second = task_summary("East second");
                second.id = "east-second".into();
                chat.apply_sidebar_task_action(
                    "east-second",
                    &TaskAction::Rename(second.title.clone()),
                    Some(second),
                    cx,
                );
            });
            let source = app.local_chat.as_ref().unwrap().clone();
            app.bulk_task_delete(
                source,
                BulkTaskDeleteRequest {
                    targets: vec![
                        bulk_target(None, "same-task"),
                        bulk_target(Some("east"), "same-task"),
                        bulk_target(Some("east"), "east-second"),
                    ],
                },
                cx,
            );
            let batch_id = app.bulk_delete.as_ref().unwrap().id;
            let pending = bulk_attempt(app, Some("east"), "same-task", batch_id);
            assert_eq!(
                bulk_delete::take_requests_for_test(),
                vec![
                    bulk_target(None, "same-task"),
                    bulk_target(Some("east"), "same-task"),
                ]
            );
            app.user_id = Some("another-account".into());
            app.complete_bulk_delete_step(pending, Err("retired connection".into()), cx);
            assert!(app.bulk_delete.is_none());
            assert!(bulk_delete::take_requests_for_test().is_empty());
            assert!(task_exists(app, Some("east"), "same-task", cx));
            assert!(task_exists(app, Some("east"), "east-second", cx));
            assert!(task_exists(app, None, "same-task", cx));

            // Late completions cannot repopulate the retired batch.
            let local = bulk_attempt(app, None, "same-task", batch_id);
            app.complete_bulk_delete_step(local, Ok(()), cx);
            assert!(task_exists(app, None, "same-task", cx));
        });
    }

    #[gpui::test]
    fn stale_task_action_results_cannot_mutate_replacement_owners(cx: &mut gpui::TestAppContext) {
        let app = project_shell(cx);
        app.update(cx, |app, cx| {
            seed_task_owners(app, cx);
            let pending = task_attempt(app, Some("east"));
            app.remote_computers.get_mut("east").unwrap().grant = [3; 16];
            app.complete_task_action(pending, Ok(Some(task_summary("Old grant"))), cx);
            assert_eq!(task_title(app, Some("east"), cx), "East task");

            let pending = task_attempt(app, Some("east"));
            let west = app.remote_computers["west"].chat.clone();
            app.remote_computers.get_mut("east").unwrap().chat = west;
            app.complete_task_action(pending, Ok(Some(task_summary("Old owner"))), cx);
            assert_eq!(task_title(app, Some("east"), cx), "West task");

            let pending = task_attempt(app, Some("east"));
            app.remote_computers.remove("east");
            app.complete_task_action(pending, Ok(Some(task_summary("Unpaired"))), cx);
            assert!(!app.remote_computers.contains_key("east"));
            assert_eq!(task_title(app, Some("west"), cx), "West task");

            let pending = task_attempt(app, None);
            app.user_id = Some("another-account".into());
            app.complete_task_action(pending, Ok(Some(task_summary("Old account"))), cx);
            assert_eq!(task_title(app, None, cx), "Local task");
            assert!(app.requested_navigation.is_none());
        });
    }

    fn rename_attempt(app: &MapleApp, computer: Option<&str>) -> PendingProjectRename {
        let target = ProjectTarget {
            computer: computer.map(str::to_string),
            path: "/same/project".into(),
        };
        let (owner, grant) = app.project_owner(&target).unwrap();
        let Screen::Chat(source) = &app.screen else {
            panic!("chat fixture")
        };
        PendingProjectRename {
            target,
            account: "user".into(),
            owner: owner.entity_id(),
            grant,
            source: source.downgrade(),
        }
    }

    fn label(app: &MapleApp, computer: Option<&str>, cx: &App) -> String {
        let (chat, _) = app
            .project_owner(&ProjectTarget {
                computer: computer.map(str::to_string),
                path: "/same/project".into(),
            })
            .unwrap();
        chat.read(cx)
            .computer_snapshot("Fixture".into(), cx)
            .projects
            .into_iter()
            .find(|project| project.path == "/same/project")
            .unwrap()
            .label
            .to_string()
    }

    #[gpui::test]
    fn project_rename_results_route_by_computer_without_navigation(cx: &mut gpui::TestAppContext) {
        let app = project_shell(cx);
        app.update(cx, |app, cx| {
            let Screen::Chat(active) = &app.screen else { panic!("chat fixture") };
            let active_id = active.entity_id();
            let navigation = active.read(cx).navigation_generation();
            let pending = rename_attempt(app, Some("east"));
            app.complete_project_rename(pending, Ok(project_roots("Renamed east").into_iter().next().unwrap()), cx);
            assert_eq!(label(app, Some("east"), cx), "Renamed east");
            assert_eq!(label(app, Some("west"), cx), "West name");
            assert_eq!(label(app, None, cx), "Local name");
            assert!(matches!(&app.screen, Screen::Chat(chat) if chat.entity_id() == active_id && chat.read(cx).navigation_generation() == navigation));
            assert!(app.selected_host.is_none());
            assert!(app.requested_navigation.is_none());

            let east = app.remote_computers["east"].chat.as_ref().unwrap().clone();
            app.screen = Screen::Chat(east.clone());
            app.selected_host = Some("east".into());
            let pending = rename_attempt(app, None);
            app.complete_project_rename(pending, Ok(project_roots("Renamed local").into_iter().next().unwrap()), cx);
            assert_eq!(label(app, None, cx), "Renamed local");
            assert_eq!(label(app, Some("east"), cx), "Renamed east");
            assert!(matches!(&app.screen, Screen::Chat(chat) if chat.entity_id() == east.entity_id()));
            assert_eq!(app.selected_host.as_deref(), Some("east"));
            assert!(app.requested_navigation.is_none());

            let pending = rename_attempt(app, Some("west"));
            app.complete_project_rename(pending, Err("Connection closed".into()), cx);
            assert_eq!(label(app, Some("west"), cx), "West name");
            assert!(matches!(&app.screen, Screen::Chat(chat) if chat.entity_id() == east.entity_id()));
        });
    }

    #[gpui::test]
    fn stale_project_rename_never_repopulates_an_account_or_pairing(cx: &mut gpui::TestAppContext) {
        let app = project_shell(cx);
        app.update(cx, |app, cx| {
            let pending = rename_attempt(app, Some("east"));
            app.remote_computers.get_mut("east").unwrap().grant = [3; 16];
            app.complete_project_rename(
                pending,
                Ok(project_roots("Old grant").into_iter().next().unwrap()),
                cx,
            );
            assert_eq!(label(app, Some("east"), cx), "East name");

            let pending = rename_attempt(app, Some("east"));
            let west = app.remote_computers["west"].chat.clone();
            app.remote_computers.get_mut("east").unwrap().chat = west;
            app.complete_project_rename(
                pending,
                Ok(project_roots("Old owner").into_iter().next().unwrap()),
                cx,
            );
            assert_eq!(label(app, Some("east"), cx), "West name");

            let pending = rename_attempt(app, Some("east"));
            app.remote_computers.remove("east");
            app.complete_project_rename(
                pending,
                Ok(project_roots("Unpaired").into_iter().next().unwrap()),
                cx,
            );
            assert!(!app.remote_computers.contains_key("east"));

            let pending = rename_attempt(app, None);
            app.user_id = Some("another-account".into());
            app.complete_project_rename(
                pending,
                Ok(project_roots("Old account").into_iter().next().unwrap()),
                cx,
            );
            assert_eq!(label(app, None, cx), "Local name");
        });
    }

    #[gpui::test]
    fn unavailable_project_rename_does_not_connect_or_queue_navigation(
        cx: &mut gpui::TestAppContext,
    ) {
        let app = project_shell(cx);
        app.update(cx, |app, cx| {
            let source = app.local_chat.as_ref().unwrap().clone();
            // The cached fixture has not finished its initial navigation
            // snapshot, so no mutation may be sent through it yet.
            app.rename_project(
                source.clone(),
                ProjectRenameRequest {
                    target: ProjectTarget {
                        computer: Some("east".into()),
                        path: "/same/project".into(),
                    },
                    name: "Not sent".into(),
                },
                cx,
            );
            assert!(app.remote_bridges.borrow().is_empty());
            assert_eq!(app.next_connection_attempt, 0);
            assert!(app.requested_navigation.is_none());
            assert!(app.selected_host.is_none());
            assert!(
                matches!(&app.screen, Screen::Chat(chat) if chat.entity_id() == source.entity_id())
            );
            assert_eq!(label(app, Some("east"), cx), "East name");
        });
    }

    fn bounds(width: f32, height: f32) -> Bounds<gpui::Pixels> {
        Bounds::new(gpui::point(px(0.), px(0.)), size(px(width), px(height)))
    }

    #[gpui::test]
    fn failed_tray_quit_opens_a_visible_confirmation_without_an_existing_window(
        cx: &mut gpui::TestAppContext,
    ) {
        assert!(cx.windows().is_empty());
        cx.update(|cx| show_quit_warning("A host drain is still pending.".into(), cx));
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
        let mut view = gpui::VisualTestContext::from_window(cx.windows()[0], cx);
        view.run_until_parked();
        assert!(view.debug_bounds("retry-maple-quit").is_some());
        assert!(view.debug_bounds("quit-maple-anyway").is_none());
        let keep = view.debug_bounds("keep-maple-open").unwrap();
        view.simulate_click(keep.center(), gpui::Modifiers::default());
        view.run_until_parked();
        assert!(
            cx.windows().is_empty(),
            "Keep open dismisses the confirmation, not the app"
        );
    }

    #[gpui::test]
    fn a_second_quit_prompt_replaces_the_first_instead_of_stacking(cx: &mut gpui::TestAppContext) {
        assert!(cx.windows().is_empty());
        cx.update(|cx| show_quit_warning("A first drain failed.".into(), cx));
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
        cx.update(|cx| show_quit_warning("A second drain failed.".into(), cx));
        cx.run_until_parked();
        assert_eq!(
            cx.windows().len(),
            1,
            "showing a new prompt replaces the open one instead of stacking"
        );
        let mut survivor = gpui::VisualTestContext::from_window(cx.windows()[0], cx);
        assert!(
            survivor.update(|window, cx| matches!(
                &window.root::<QuitPrompt>().flatten().unwrap().read(cx).kind,
                QuitPromptKind::Failed(UiText::Raw(message)) if message == "A second drain failed."
            )),
            "the newest prompt is the one that stays"
        );
    }

    #[test]
    fn quit_prompt_body_lists_live_work_then_closes() {
        let _localization = ui::i18n::TestLocalizationGuard::enable();
        let messages = ui::i18n::MessageCache::default();
        let activity = HostActivity {
            running_tasks: 2,
            acp_clients: 1,
            remote_controllers: 1,
            background_tasks: 1,
            local_api_running: true,
            local_api_requests: 3,
        };
        assert_eq!(
            quit_activity_body(&activity, &messages).as_ref(),
            "2 running tasks, 1 attached editor, 1 remote controller, 1 background job, and 3 API \
             requests. Quitting stops the host, including the local API, and then closes."
        );
        // Only the API listener is live: no list, and the host drains alone.
        let activity = HostActivity {
            local_api_running: true,
            ..Default::default()
        };
        assert_eq!(
            quit_activity_body(&activity, &messages).as_ref(),
            "Quitting stops the host, including the local API, and then closes."
        );
        // An idle host, as the debug loop shows, has nothing to list.
        assert_eq!(
            quit_activity_body(&HostActivity::default(), &messages).as_ref(),
            "Quitting stops the host and then closes."
        );
        // A single item keeps the [1] arm's plain period join.
        let activity = HostActivity {
            running_tasks: 1,
            ..Default::default()
        };
        assert_eq!(
            quit_activity_body(&activity, &messages).as_ref(),
            "1 running task. Quitting stops the host and then closes."
        );
        // Two items join without the serial comma.
        let activity = HostActivity {
            running_tasks: 1,
            acp_clients: 2,
            ..Default::default()
        };
        assert_eq!(
            quit_activity_body(&activity, &messages).as_ref(),
            "1 running task and 2 attached editors. Quitting stops the host and then closes."
        );
    }

    #[test]
    fn fullscreen_does_not_replace_the_windowed_state() {
        let windowed = window_state_for(WindowBounds::Windowed(bounds(1280., 860.))).unwrap();
        assert_eq!((windowed.width, windowed.height), (1280., 860.));
        assert!(!windowed.maximized);

        let maximized = window_state_for(WindowBounds::Maximized(bounds(1280., 860.))).unwrap();
        assert!(maximized.maximized);

        assert!(window_state_for(WindowBounds::Fullscreen(bounds(3840., 2160.))).is_none());
    }

    #[test]
    fn window_identity_and_title_match_the_packaging_metadata() {
        let options = main_window_options((WindowBounds::Windowed(bounds(1280., 860.)), None));
        let info = serde_json::to_value(crate::profile::build_info()).unwrap();
        assert_eq!(options.app_id.as_deref(), info["bundle_id"].as_str());
        assert_eq!(
            options.titlebar.unwrap().title.unwrap().as_ref(),
            info["display_name"].as_str().unwrap()
        );
    }
}
