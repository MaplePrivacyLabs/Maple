//! Modular GPUI integration tests for Uniform Strict CAS permission updates,
//! 300ms spinner delay, A->B->A bounce-back coalescing, conditional revision
//! retirement, recovered `Ok(Rejected)` send receipts, unsupported old v7
//! remote hosts, and non-terminal automatic connection recovery.

use super::*;
use crate::host::{RemoteClient, ipc, protocol, receipts::Outcome};
use gpui::{MouseButton, TestAppContext, VisualTestContext};
use maple_agent::agent::{
    AgentPermissionMode, AgentResolveTaskSettingsResult, AgentSendDecision, AgentServiceEvent,
    AgentSessionSummary, AgentTaskState, AgentUpdateTaskSettingsResult, SendRejectionReason,
    TaskSettingsRejectionReason, TaskSettingsSnapshot, TaskSettingsValues,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[derive(Clone)]
struct ObservedCall {
    id: u64,
    method: String,
    params: Value,
}

struct SettingsHost {
    backend: Arc<AgentBackend>,
    requests: Arc<Mutex<Vec<ObservedCall>>>,
    replies: mpsc::UnboundedSender<(u64, Result<Value, String>)>,
    runtime: Option<tokio::runtime::Runtime>,
    _root: tempfile::TempDir,
}

impl SettingsHost {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let endpoint = ipc::Endpoint::for_test(root.path().to_path_buf());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let (replies, mut responses) = mpsc::unbounded_channel::<(u64, Result<Value, String>)>();
        let backend = runtime.block_on(async {
            let (client, server) = tokio::io::duplex(64 * 1024);
            tokio::spawn(async move {
                let (mut input, mut output) = tokio::io::split(server);
                let (incoming, mut received) = mpsc::channel(32);
                let reader = tokio::spawn(async move {
                    while let Ok(request) = protocol::read::<protocol::Request>(&mut input).await {
                        if incoming.send(request).await.is_err() {
                            break;
                        }
                    }
                });
                loop {
                    let response = tokio::select! {
                        reply = responses.recv() => {
                            let Some(reply) = reply else { break };
                            reply
                        }
                        request = received.recv() => {
                            let Some(request) = request else { break };
                            recorded.lock().unwrap().push(ObservedCall {
                                id: request.id,
                                method: request.method.clone(),
                                params: request.params.clone(),
                            });
                            if matches!(
                                request.method.as_str(),
                                "update_task_settings"
                                    | "resolve_task_settings_change"
                                    | "send_message"
                                    | "resolve_send"
                            ) {
                                continue;
                            }
                            let result = match request.method.as_str() {
                                "set_ui_settings"
                                | "set_remote_sidebar"
                                | "set_composer_drafts"
                                | "flush_ui_settings"
                                | "detach" => Ok(Value::Null),
                                "get_ui_settings" => Ok(serde_json::to_value(
                                    crate::settings::AppSettings::default(),
                                )
                                .unwrap()),
                                "get_remote_sidebars" => Ok(json!({})),
                                "get_composer_drafts" => Ok(serde_json::to_value(
                                    crate::settings::ComposerDrafts::default(),
                                )
                                .unwrap()),
                                "list_slash_commands" => Ok(json!([])),
                                _ => Err("fixture operation unavailable".into()),
                            };
                            (request.id, result)
                        }
                    };
                    if protocol::write(
                        &mut output,
                        &protocol::Message::Response {
                            failure: None,
                            id: response.0,
                            result: response.1,
                        },
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                }
                reader.abort();
            });
            Arc::new(AgentBackend::from_host_client_for_test(
                RemoteClient::attach_for_test(
                    endpoint,
                    Box::new(client),
                    protocol::Welcome {
                        version: protocol::VERSION,
                        pid: std::process::id(),
                        build: protocol::BUILD.into(),
                        user_id: Some("user".into()),
                        store: maple_agent::store::StoreState::Open,
                    },
                ),
            ))
        });
        Self {
            backend,
            requests,
            replies,
            runtime: Some(runtime),
            _root: root,
        }
    }

    fn calls(&self, method: &str) -> Vec<ObservedCall> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.method == method)
            .cloned()
            .collect()
    }

    fn reply(&self, call: &ObservedCall, result: Result<Value, String>) {
        self.replies.send((call.id, result)).unwrap();
    }
}

impl Drop for SettingsHost {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

struct PermissionWindowHost(Entity<ChatScreen>);

impl Render for PermissionWindowHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(1200.))
            .h(px(800.))
            .flex()
            .flex_col()
            .child(self.0.clone())
    }
}

fn task_row(id: &str, mode: AgentPermissionMode, rev: u64) -> AgentSessionSummary {
    AgentSessionSummary {
        id: id.into(),
        title: "Task".into(),
        project_root: "/work/maple".into(),
        created_ms: 1,
        updated_ms: 1,
        message_count: 1,
        model: Some("gpt-5".into()),
        web_enabled: false,
        permission_mode: mode,
        state: AgentTaskState::Active,
        acp: false,
        thinking_level: None,
        config_revision: Some(rev),
    }
}

fn snap(inc: &str, rev: u64, mode: AgentPermissionMode) -> TaskSettingsSnapshot {
    TaskSettingsSnapshot {
        incarnation: inc.into(),
        revision: rev,
        settings: TaskSettingsValues {
            permission_mode: mode,
        },
    }
}

fn open_settings_window(
    backend: Arc<AgentBackend>,
    cx: &mut TestAppContext,
    setup: impl FnOnce(&mut ChatScreen, &mut Context<ChatScreen>),
) -> (Entity<ChatScreen>, &mut VisualTestContext) {
    cx.executor().allow_parking();
    let chat = cx.new(|cx| {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        crate::desktop::register_key_bindings(cx);
        let mut chat = ChatScreen::new_without_start(backend, "user".into(), cx);
        chat.selected_session = Some("s1".into());
        chat.booting = false;
        chat.trust_prompts = false;
        chat.sidebar
            .update(cx, |sidebar, _| sidebar.reset_persisted_for_test());
        setup(&mut chat, cx);
        chat
    });
    let (_, cx) = cx.add_window_view(|_, _| PermissionWindowHost(chat.clone()));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (chat, cx)
}

fn wait_for(
    cx: &mut VisualTestContext,
    label: &str,
    mut ready: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..500 {
        cx.run_until_parked();
        if ready(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {label}");
}

/// Strict CAS conflict immediately installs authoritative truth, displays a
/// live-retranslatable conflict notice, and leaves the permission picker
/// immediately clickable against the fresh revision without manual refresh.
#[gpui::test]
fn strict_cas_conflict_installs_authoritative_truth_and_stays_immediately_clickable(
    cx: &mut TestAppContext,
) {
    let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
    crate::ui::i18n::apply_preference(Some("en"));
    let host = SettingsHost::new();
    let (chat, cx) = open_settings_window(host.backend.clone(), cx, |this, _| {
        this.sessions = vec![task_row("s1", AgentPermissionMode::Auto, 1)];
        this.settings_store
            .observe_snapshot("s1", snap("inc-1", 1, AgentPermissionMode::Auto));
        this.sync_displayed_permission_mode();
    });

    // User picks FullAccess from base_revision 1.
    chat.update(cx, |this, cx| {
        this.set_permission_mode(AgentPermissionMode::FullAccess, cx);
    });
    wait_for(cx, "first update_task_settings", |_| {
        host.calls("update_task_settings").len() == 1
    });
    let call1 = host.calls("update_task_settings")[0].clone();
    assert_eq!(call1.params[1]["baseRevision"], json!(1));

    // Another computer already changed the task to ReadOnly at rev 2.
    let conflict = AgentUpdateTaskSettingsResult::Conflict {
        reason: TaskSettingsRejectionReason::RevisionConflict,
        current: snap("inc-1", 2, AgentPermissionMode::ReadOnly),
        session: task_row("s1", AgentPermissionMode::ReadOnly, 2),
    };
    host.reply(&call1, Ok(serde_json::to_value(conflict).unwrap()));

    wait_for(cx, "conflict applied", |cx| {
        chat.read_with(cx, |this, _| {
            !this.selected_mode_change_pending()
                && this.permission_mode == AgentPermissionMode::ReadOnly
        })
    });

    chat.read_with(cx, |this, _| {
        let notice = this.notice.as_ref().expect("conflict notice shown");
        assert!(notice.resolve().contains("Read only"));
        // Switching locale dynamically re-translates the conflict notice & mode name!
        crate::ui::i18n::apply_preference(Some("es"));
        assert!(notice.resolve().contains("Solo lectura"));
        crate::ui::i18n::apply_preference(Some("en"));
    });

    // Immediately clicking Auto sends a fresh CAS write against base_revision 2.
    chat.update(cx, |this, cx| {
        this.set_permission_mode(AgentPermissionMode::Auto, cx);
    });
    wait_for(cx, "second update_task_settings", |_| {
        host.calls("update_task_settings").len() == 2
    });
    let call2 = host.calls("update_task_settings")[1].clone();
    assert_eq!(call2.params[1]["baseRevision"], json!(2));
    assert_eq!(call2.params[1]["patch"]["permissionMode"], json!("auto"));
}

/// Pending mode change delays the chip spinner for 300ms so fast saves never
/// flash, AND supports bouncing back A -> B -> A while A -> B is still in flight.
#[gpui::test]
fn pending_mode_change_delays_spinner_300ms_and_supports_bounce_back_a_b_a(
    cx: &mut TestAppContext,
) {
    let start = Instant::now();
    motion::set_test_now(Some(start));
    cx.update(|cx| cx.set_reduce_motion(true));
    let host = SettingsHost::new();
    let (chat, cx) = open_settings_window(host.backend.clone(), cx, |this, _| {
        this.sessions = vec![task_row("s1", AgentPermissionMode::Auto, 1)];
        this.settings_store
            .observe_snapshot("s1", snap("inc-1", 1, AgentPermissionMode::Auto));
        this.sync_displayed_permission_mode();
    });

    chat.update(cx, |this, cx| {
        this.set_permission_mode(AgentPermissionMode::FullAccess, cx);
    });
    wait_for(cx, "first write in flight", |_| {
        host.calls("update_task_settings").len() == 1
    });

    // At +100ms: pending, no spinner yet.
    motion::set_test_now(Some(start + Duration::from_millis(100)));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("composer-mode-spinner").is_none(),
        "spinner must not appear before 300ms"
    );

    // At +350ms: spinner appears in place of the mode icon.
    motion::set_test_now(Some(start + Duration::from_millis(350)));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("composer-mode-spinner").is_some(),
        "spinner must appear after 300ms while save is in flight"
    );

    // User bounces back to Auto while FullAccess is still in flight!
    chat.update(cx, |this, cx| {
        this.set_permission_mode(AgentPermissionMode::Auto, cx);
    });
    assert_eq!(
        host.calls("update_task_settings").len(),
        1,
        "coalesced bounce-back waits for the first write to settle"
    );
    chat.read_with(cx, |this, _| {
        assert_eq!(this.permission_mode, AgentPermissionMode::Auto);
        assert!(this.selected_mode_change_pending());
    });

    // First write (FullAccess) lands at rev 2 -> reducer immediately dispatches
    // the coalesced bounce-back (Auto) against base_revision 2!
    let call1 = host.calls("update_task_settings")[0].clone();
    let applied1 = AgentUpdateTaskSettingsResult::Applied {
        snapshot: snap("inc-1", 2, AgentPermissionMode::FullAccess),
        session: task_row("s1", AgentPermissionMode::FullAccess, 2),
    };
    host.reply(&call1, Ok(serde_json::to_value(applied1).unwrap()));

    wait_for(cx, "coalesced bounce-back write", |_| {
        host.calls("update_task_settings").len() == 2
    });
    let call2 = host.calls("update_task_settings")[1].clone();
    assert_eq!(call2.params[1]["baseRevision"], json!(2));
    assert_eq!(call2.params[1]["patch"]["permissionMode"], json!("auto"));

    let applied2 = AgentUpdateTaskSettingsResult::Applied {
        snapshot: snap("inc-1", 3, AgentPermissionMode::Auto),
        session: task_row("s1", AgentPermissionMode::Auto, 3),
    };
    host.reply(&call2, Ok(serde_json::to_value(applied2).unwrap()));
    wait_for(cx, "bounce-back settled", |cx| {
        chat.read_with(cx, |this, _| {
            !this.selected_mode_change_pending()
                && this.permission_mode == AgentPermissionMode::Auto
        })
    });
    motion::set_test_now(None);
}

/// An uncertain mode-change failure transitions to conditional revision
/// retirement (`resolve_task_settings_change`) and unlocks the composer once
/// the host confirms the authoritative snapshot.
#[gpui::test]
fn uncertain_mode_change_resolves_via_conditional_retirement_and_unlocks(cx: &mut TestAppContext) {
    let host = SettingsHost::new();
    let (chat, cx) = open_settings_window(host.backend.clone(), cx, |this, _| {
        this.sessions = vec![task_row("s1", AgentPermissionMode::Auto, 1)];
        this.settings_store
            .observe_snapshot("s1", snap("inc-1", 1, AgentPermissionMode::Auto));
        this.sync_displayed_permission_mode();
    });

    chat.update(cx, |this, cx| {
        this.set_permission_mode(AgentPermissionMode::FullAccess, cx);
    });
    wait_for(cx, "update in flight", |_| {
        host.calls("update_task_settings").len() == 1
    });
    let op_id = host.calls("update_task_settings")[0].params[1]["operationId"]
        .as_str()
        .unwrap()
        .to_string();

    // Simulate a per-call timeout -> reducer issues resolve_task_settings_change.
    chat.update(cx, |this, cx| {
        this.finish_task_settings_update(
            "s1",
            &op_id,
            Err(UiFailure::Host(crate::backend::HostFailure::new(
                "settings-sync-timeout",
                "Timed out waiting for host",
            ))),
            cx,
        );
    });
    wait_for(cx, "conditional retirement dispatched", |_| {
        host.calls("resolve_task_settings_change").len() == 1
    });
    let retire_call = host.calls("resolve_task_settings_change")[0].clone();
    assert_eq!(retire_call.params[1]["lostBaseRevision"], json!(1));

    let retired = AgentResolveTaskSettingsResult {
        retired: true,
        snapshot: snap("inc-1", 2, AgentPermissionMode::Auto),
        session: task_row("s1", AgentPermissionMode::Auto, 2),
    };
    host.reply(&retire_call, Ok(serde_json::to_value(retired).unwrap()));

    wait_for(cx, "retirement settled", |cx| {
        chat.read_with(cx, |this, _| !this.selected_mode_change_pending())
    });
    chat.read_with(cx, |this, _| {
        assert_eq!(this.permission_mode, AgentPermissionMode::Auto);
        assert!(this.notice.is_some());
        assert_eq!(
            this.settings_store.send_gate("s1", true),
            settings_state::SendSettingsGate::Ready(maple_agent::agent::SettingsPrecondition {
                incarnation: "inc-1".into(),
                revision: 2,
                permission_mode: AgentPermissionMode::Auto,
            })
        );
    });
}

/// A recovered `Outcome::Finished(Ok(AgentSendDecision::Rejected { .. }))`
/// receipt must NEVER silently claim the host received the message: it installs
/// authoritative settings, restores draft text + staged attachments + active
/// queue edit, and shows `chat-send-mode-changed-restored`.
#[gpui::test]
fn recovered_ok_rejected_send_receipt_restores_draft_attachments_and_queue_edit(
    cx: &mut TestAppContext,
) {
    let host = SettingsHost::new();
    let (chat, cx) = open_settings_window(host.backend.clone(), cx, |this, _| {
        this.sessions = vec![task_row("s1", AgentPermissionMode::FullAccess, 1)];
        this.settings_store
            .observe_snapshot("s1", snap("inc-1", 1, AgentPermissionMode::FullAccess));
        this.sync_displayed_permission_mode();
        this.set_queue(vec![AgentQueuedMessage {
            queue_id: "q-1".into(),
            message_id: "m-1".into(),
            session_id: "s1".into(),
            text: "old queued".into(),
            attachments: Vec::new(),
            created_ms: 1,
        }]);
    });

    chat.update(cx, |this, cx| {
        let send_id = "send-rejected-1".to_string();
        let attachment = DraftAttachment::for_test(9, "spec.png", true);
        this.unresolved_sends.insert(
            send_id.clone(),
            UnresolvedSend {
                backend: this.backend.clone(),
                outcome: None,
                session: "s1".into(),
                text: "edited queued message".into(),
                attachments: vec![attachment],
                from_composer: true,
                queue_edit_restore: Some(action_intents::QueueEditRestore {
                    queue_id: "q-1".into(),
                    stashed_draft: "stashed normal draft".into(),
                }),
            },
        );
        let rejected = AgentSendDecision::Rejected {
            reason: SendRejectionReason::SettingsMismatch,
            current: snap("inc-1", 2, AgentPermissionMode::ReadOnly),
        };
        this.apply_send_receipt(
            &send_id,
            Some(Outcome::Finished(Ok(
                serde_json::to_value(rejected).unwrap()
            ))),
            cx,
        );

        assert_eq!(this.permission_mode, AgentPermissionMode::ReadOnly);
        assert_eq!(
            this.composer_text(cx).as_deref(),
            Some("edited queued message"),
            "draft text must be restored into the composer"
        );
        assert_eq!(this.draft_attachments.len(), 1);
        assert_eq!(this.draft_attachments[0].name, "spec.png");
        let edit = this
            .queue_edit
            .as_ref()
            .expect("queue edit must be restored cleanly");
        assert_eq!(edit.queue_id, "q-1");
        assert_eq!(edit.draft, "stashed normal draft");
        assert_eq!(
            this.notice.as_ref(),
            Some(&UiText::context(
                "chat-send-mode-changed-restored",
                "mode",
                UiText::key(composer::mode_label(AgentPermissionMode::ReadOnly)),
            ))
        );
        assert!(!this.unresolved_sends.contains_key(&send_id));
    });
}

/// On an old v7 remote host without `task_settings_v1`, the permissions menu
/// renders read-only disabled segments with a pinned Update action that emits
/// `OpenSettingsSection(Section::Remote)`.
#[gpui::test]
fn unsupported_old_v7_remote_host_renders_read_only_chip_and_update_cta(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let remote_backend = Arc::new(AgentBackend::for_remote_test("old-mac").unwrap());
    let (chat, cx) = open_settings_window(remote_backend, cx, |this, _| {
        this.sessions = vec![task_row("s1", AgentPermissionMode::Auto, 0)];
        this.remote_task_settings_supported = Some(false);
        this.permission_mode = AgentPermissionMode::Auto;
    });

    let emitted = Arc::new(Mutex::new(Vec::<Section>::new()));
    let captured = emitted.clone();
    cx.update(|_, app| {
        app.subscribe(&chat, move |_, event: &OpenSettingsSection, _| {
            captured.lock().unwrap().push(event.0);
        })
        .detach();
    });

    // Open the permissions popover from the strip.
    let mode_btn = cx
        .debug_bounds("permission-mode-menu")
        .expect("permission mode trigger");
    cx.simulate_click(mode_btn.center(), Default::default());
    cx.run_until_parked();

    let update_btn = cx
        .debug_bounds("mode-remote-update")
        .expect("Update CTA shown for unsupported remote host");
    cx.simulate_mouse_move(update_btn.center(), None, Default::default());
    cx.simulate_mouse_down(update_btn.center(), MouseButton::Left, Default::default());
    cx.simulate_mouse_up(update_btn.center(), MouseButton::Left, Default::default());
    cx.run_until_parked();

    assert_eq!(*emitted.lock().unwrap(), vec![Section::Remote]);
}

/// Non-terminal `HostDisconnected` never wedges the screen as permanently ended
/// (`connection_ended()` remains `false`), never instructs the user to "Reopen
/// Maple" in any locale, and keeps recovery automatic.
#[gpui::test]
fn non_terminal_host_disconnect_never_wedges_or_says_reopen_maple(cx: &mut TestAppContext) {
    let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
    for locale in ["en", "de", "es", "ko"] {
        crate::ui::i18n::apply_preference(Some(locale));
        for key in ["chat-host-unavailable", "chat-host-reload-failed"] {
            let text = tr(key);
            assert!(
                !text.to_lowercase().contains("reopen maple"),
                "{locale}/{key} must never instruct user to reopen Maple: {text}"
            );
        }
    }
    crate::ui::i18n::apply_preference(Some("en"));

    let host = SettingsHost::new();
    let (chat, cx) = open_settings_window(host.backend.clone(), cx, |this, _| {
        this.sessions = vec![task_row("s1", AgentPermissionMode::Auto, 1)];
    });

    chat.update(cx, |this, cx| {
        this.handle_service_event(AgentServiceEvent::HostDisconnected, cx);
        assert!(
            !this.connection_ended(),
            "local/transient HostDisconnected must never permanently wedge connection_ended()"
        );
        assert!(this.is_host_unavailable());

        // RemoteAccessEnded IS terminal (explicitly revoked remote grant).
        this.handle_service_event(
            AgentServiceEvent::RemoteAccessEnded("Remote access was revoked.".into()),
            cx,
        );
        assert!(this.connection_ended());
    });
}

/// Fail-safe uncertainty: even an uncoded transport error on
/// `update_task_settings` must trigger conditional revision retirement
/// (`resolve_task_settings_change`) rather than clearing pending state.
#[gpui::test]
fn uncoded_transport_error_on_mode_change_triggers_conditional_retirement(cx: &mut TestAppContext) {
    let host = SettingsHost::new();
    let (chat, cx) = open_settings_window(host.backend.clone(), cx, |this, _| {
        this.sessions = vec![task_row("s1", AgentPermissionMode::ReadOnly, 1)];
        this.settings_store
            .observe_snapshot("s1", snap("inc-1", 1, AgentPermissionMode::ReadOnly));
        this.sync_displayed_permission_mode();
    });

    chat.update(cx, |this, cx| {
        this.set_permission_mode(AgentPermissionMode::FullAccess, cx);
    });
    wait_for(cx, "update dispatched", |_| {
        host.calls("update_task_settings").len() == 1
    });
    let call = host.calls("update_task_settings")[0].clone();
    // Reply with an uncoded stream/transport error (just like a dropped QUIC reply).
    host.reply(&call, Err("Remote transfer stopped making progress".into()));

    wait_for(cx, "retirement issued on uncoded transport error", |_| {
        host.calls("resolve_task_settings_change").len() == 1
    });
    let retire = host.calls("resolve_task_settings_change")[0].clone();
    assert_eq!(retire.params[1]["lostBaseRevision"], json!(1));
}

/// Editing a queued message when the composer already holds a stashed draft
/// must defer restoring the stashed draft until `Admitted` so a `Rejected`
/// response restores the queue edit cleanly instead of losing it in KeepRetained.
#[gpui::test]
fn queue_edit_with_stashed_draft_restores_edit_on_rejected_and_stashed_draft_on_admitted(
    cx: &mut TestAppContext,
) {
    let host = SettingsHost::new();
    let (chat, cx) = open_settings_window(host.backend.clone(), cx, |this, cx| {
        this.sessions = vec![task_row("s1", AgentPermissionMode::Auto, 1)];
        this.settings_store
            .observe_snapshot("s1", snap("inc-1", 1, AgentPermissionMode::Auto));
        this.sync_displayed_permission_mode();
        this.active_runs.insert("s1".into(), "run-1".into());
        this.set_queue(vec![AgentQueuedMessage {
            queue_id: "q-1".into(),
            message_id: "m-1".into(),
            session_id: "s1".into(),
            text: "old queued".into(),
            attachments: Vec::new(),
            created_ms: 1,
        }]);
        this.queue_edit = Some(QueueEdit {
            queue_id: "q-1".into(),
            draft: "stashed composer draft".into(),
        });
        this.composer
            .clone()
            .unwrap()
            .update(cx, |input, cx| input.set_text("edited queued text", cx));
    });

    // Submit the queue edit through the REAL dispatch path.
    chat.update(cx, |this, cx| {
        this.send_inner(cx);
        // While awaiting admission, composer is empty (stashed draft deferred).
        assert_eq!(this.composer_text(cx).as_deref(), Some(""));
    });
    wait_for(cx, "queue edit send_message", |_| {
        host.calls("send_message").len() == 1
    });
    let call1 = host.calls("send_message")[0].clone();

    // Host rejects due to settings mismatch -> queue edit AND stashed draft restore!
    let rejected = AgentSendDecision::Rejected {
        reason: SendRejectionReason::SettingsMismatch,
        current: snap("inc-1", 2, AgentPermissionMode::ReadOnly),
    };
    host.reply(&call1, Ok(serde_json::to_value(rejected).unwrap()));

    wait_for(cx, "queue edit restored", |cx| {
        chat.read_with(cx, |this, _| this.queue_edit.is_some())
    });
    chat.update(cx, |this, cx| {
        assert_eq!(
            this.composer_text(cx).as_deref(),
            Some("edited queued text")
        );
        assert_eq!(
            this.queue_edit.as_ref().map(|e| e.draft.as_str()),
            Some("stashed composer draft")
        );
        // Now re-submit against rev 2 -> Admitted restores the stashed draft!
        this.send_inner(cx);
    });
    wait_for(cx, "second queue edit send_message", |_| {
        host.calls("send_message").len() == 2
    });
    let call2 = host.calls("send_message")[1].clone();
    assert_eq!(call2.params[1]["expectedSettings"]["revision"], json!(2));
    let admitted = AgentSendDecision::Admitted {
        run_id: "run-1".into(),
        disposition: maple_agent::agent::SendDisposition::UpdatedQueued,
        queue_id: Some("q-1".into()),
    };
    host.reply(&call2, Ok(serde_json::to_value(admitted).unwrap()));

    wait_for(cx, "stashed draft restored after admission", |cx| {
        chat.update(cx, |this, cx| {
            this.composer_text(cx).as_deref() == Some("stashed composer draft")
        })
    });
}
