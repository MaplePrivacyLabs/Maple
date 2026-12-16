//! Composer upload/admission interleavings through the real backend facade and
//! framed IPC client. The host holds individual replies; no model or account is used.

use super::*;
use crate::host::{RemoteClient, ipc, protocol, receipts::Outcome};
use gpui::TestAppContext;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

#[derive(Clone)]
struct ObservedRequest {
    id: u64,
    method: String,
    send_id: Option<String>,
    params: Value,
}

struct UploadHost {
    backend: Arc<AgentBackend>,
    requests: Arc<Mutex<Vec<ObservedRequest>>>,
    replies: mpsc::UnboundedSender<(u64, Result<Value, String>)>,
    runtime: Option<tokio::runtime::Runtime>,
    _root: tempfile::TempDir,
}

impl UploadHost {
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
                // Keep reads outside select! so a released reply cannot cancel
                // a partially consumed request frame.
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
                            recorded.lock().unwrap().push(ObservedRequest {
                                id: request.id,
                                method: request.method.clone(),
                                send_id: request.send_id,
                                params: request.params,
                            });
                            if matches!(request.method.as_str(), "import_attachment" | "attachment_upload_status" | "send_message" | "send_outcome" | "stop_runtime") {
                                continue;
                            }
                            let result = match request.method.as_str() {
                                "cancel_run" | "cancel_attachment_upload" | "set_ui_settings" | "set_remote_sidebar" | "set_composer_drafts" | "flush_ui_settings" | "logout_and_clear" | "detach" => Ok(Value::Null),
                                "get_ui_settings" => Ok(serde_json::to_value(crate::settings::AppSettings::default()).unwrap()),
                                "get_remote_sidebars" => Ok(json!({})),
                                "get_composer_drafts" => Ok(serde_json::to_value(crate::settings::ComposerDrafts::default()).unwrap()),
                                "list_slash_commands" => Ok(json!([])),
                                _ => Err("Optional upload fixture operation unavailable".into()),
                            };
                            (request.id, result)
                        }
                    };
                    if protocol::write(&mut output, &protocol::Message::Response { failure: None,
                        id: response.0,
                        result: response.1,
                    }).await.is_err() {
                        break;
                    }
                }
                reader.abort();
            });
            Arc::new(AgentBackend::from_host_client_for_test(RemoteClient::attach_for_test(
                endpoint,
                Box::new(client),
                protocol::Welcome {
                    version: protocol::VERSION,
                    pid: std::process::id(),
                    build: protocol::BUILD.into(),
                    user_id: Some("user".into()),
                    store: maple_agent::store::StoreState::Open,
                },
            )))
        });
        Self {
            backend,
            requests,
            replies,
            runtime: Some(runtime),
            _root: root,
        }
    }

    fn requests(&self, method: &str) -> Vec<ObservedRequest> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.method == method)
            .cloned()
            .collect()
    }

    fn reply(&self, request: &ObservedRequest, result: Result<Value, String>) {
        self.replies.send((request.id, result)).unwrap();
    }

    fn finish_upload(&self) {
        self.reply(
            &self.requests("import_attachment")[0],
            Ok(serde_json::to_value(maple_agent::store::StoredAttachment {
                id: "0123456789abcdef0123456789abcdef".into(),
                name: "file.txt".into(),
                mime_type: "application/octet-stream".into(),
                source: "maple-attachment://0123456789abcdef0123456789abcdef".into(),
                size: 15,
                execution_path: "/synthetic-execution/file.txt".into(),
            })
            .unwrap()),
        );
    }
}

impl Drop for UploadHost {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

fn chat_window<'a>(
    host: &UploadHost,
    cx: &'a mut TestAppContext,
) -> (Entity<ChatScreen>, &'a mut gpui::VisualTestContext) {
    struct WindowHost(Entity<ChatScreen>);
    impl Render for WindowHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(1200.))
                .h(px(800.))
                .flex()
                .flex_col()
                .child(self.0.clone())
        }
    }
    cx.executor().allow_parking();
    let chat = cx.new(|cx| {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        crate::desktop::register_key_bindings(cx);
        let mut chat = ChatScreen::new_without_start(host.backend.clone(), "user".into(), cx);
        chat.selected_session = Some("s1".into());
        chat.booting = false;
        chat.trust_prompts = false;
        chat.active_runs.insert("s1".into(), "run-1".into());
        chat.sidebar
            .update(cx, |sidebar, _| sidebar.reset_persisted_for_test());
        chat
    });
    let (_, cx) = cx.add_window_view(|_, _| WindowHost(chat.clone()));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (chat, cx)
}

fn wait_for(
    cx: &mut gpui::VisualTestContext,
    label: &str,
    mut ready: impl FnMut(&mut gpui::VisualTestContext) -> bool,
) {
    for _ in 0..500 {
        cx.run_until_parked();
        if ready(cx) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("upload fixture timed out waiting for {label}");
}

fn start_upload(chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext, host: &UploadHost) {
    chat.update(cx, |chat, cx| {
        chat.draft_attachments = vec![DraftAttachment::for_test(1, "file.txt", true)];
        chat.composer
            .clone()
            .unwrap()
            .update(cx, |input, cx| input.set_text("with file", cx));
        chat.send_inner(cx);
    });
    wait_for(cx, "held import", |_| {
        host.requests("import_attachment").len() == 1
    });
    assert!(
        host.requests("send_message").is_empty(),
        "bytes precede the identified prompt"
    );
}

fn type_followup(
    chat: &Entity<ChatScreen>,
    cx: &mut gpui::VisualTestContext,
    text: &str,
    steer: bool,
) {
    chat.update(cx, |chat, cx| {
        chat.composer
            .clone()
            .unwrap()
            .update(cx, |input, cx| input.set_text(text, cx));
        if steer {
            chat.steer_text(text.into(), cx);
        } else {
            chat.send_inner(cx);
        }
    });
}

fn wait_prepared(chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext) {
    wait_for(cx, "uploaded files waiting for admission", |cx| {
        chat.update(cx, |chat, _| {
            chat.sending_previews
                .values()
                .any(|preview| preview.prepared().is_some())
        })
    });
}

#[gpui::test]
fn slow_upload_keeps_stop_queue_and_steer_operational(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    start_upload(&chat, cx, &host);
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let stop = cx
        .debug_bounds("stop-run")
        .expect("Stop remains visible during upload");
    cx.simulate_click(stop.center(), gpui::Modifiers::default());
    wait_for(cx, "Stop RPC while import remains held", |_| {
        host.requests("cancel_run").len() == 1
    });
    assert_eq!(
        host.requests("cancel_run")[0].params,
        json!(["user", "run-1"])
    );

    type_followup(&chat, cx, "queue this", false);
    wait_for(cx, "queued text admission", |_| {
        host.requests("send_message").len() == 1
    });
    let queued = host.requests("send_message")[0].clone();
    assert_eq!(queued.params[1]["text"], "queue this");
    assert_eq!(queued.params[1]["steer"], false);
    assert_eq!(queued.params[1]["attachments"], json!([]));
    host.reply(&queued, Ok(json!("run-1")));
    wait_for(cx, "queue acknowledgement", |cx| {
        chat.update(cx, |chat, _| !chat.send_pending())
    });

    type_followup(&chat, cx, "steer this", true);
    wait_for(cx, "steering admission", |_| {
        host.requests("send_message").len() == 2
    });
    let steering = host.requests("send_message")[1].clone();
    assert_eq!(steering.params[1]["text"], "steer this");
    assert_eq!(steering.params[1]["steer"], true);
    host.finish_upload();
    wait_prepared(&chat, cx);
    assert_eq!(
        host.requests("send_message").len(),
        2,
        "upload waits for the newer text admission"
    );
    host.reply(&steering, Ok(json!("run-1")));
    wait_for(cx, "file prompt after steering settles", |_| {
        host.requests("send_message").len() == 3
    });
    let file_send = host.requests("send_message")[2].clone();
    assert_eq!(file_send.params[1]["text"], "with file");
    assert_eq!(
        file_send.params[1]["attachments"],
        json!(["0123456789abcdef0123456789abcdef"])
    );
    assert_ne!(file_send.send_id, queued.send_id);
    assert_ne!(file_send.send_id, steering.send_id);
    chat.update(cx, |chat, cx| {
        let (id, upload) = chat
            .attachment_uploads
            .iter()
            .next()
            .expect("send acknowledgement is held");
        assert!(upload.fence.handed_off());
        let id = id.clone();
        chat.cancel_attachment_send(&id, cx);
    });
    assert!(
        host.requests("cancel_attachment_upload").is_empty(),
        "cancellation cannot win after prompt handoff"
    );
    host.reply(&file_send, Ok(json!("run-1")));
    wait_for(cx, "file acknowledgement", |cx| {
        chat.update(cx, |chat, _| chat.attachment_uploads.is_empty())
    });
}

#[gpui::test]
fn steer_default_changes_only_new_active_run_messages(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    chat.update(cx, |chat, _| chat.steer_active_run_messages = true);

    type_followup(&chat, cx, "steer by default", false);
    wait_for(cx, "default steering admission", |_| {
        host.requests("send_message").len() == 1
    });
    let steering = host.requests("send_message")[0].clone();
    assert_eq!(steering.params[1]["text"], "steer by default");
    assert_eq!(steering.params[1]["steer"], true);
    assert_eq!(steering.params[1]["queueId"], Value::Null);
    host.reply(&steering, Ok(json!("run-1")));
    wait_for(cx, "default steering acknowledgement", |cx| {
        chat.update(cx, |chat, _| !chat.send_pending())
    });

    // The preference is only for new messages. Ordinary submission of an
    // existing queue edit retains its place, exactly as it does in Queue mode.
    chat.update(cx, |chat, cx| {
        chat.queue_edit = Some(QueueEdit {
            queue_id: "q1".into(),
            draft: "draft before editing".into(),
        });
        chat.composer
            .clone()
            .unwrap()
            .update(cx, |input, cx| input.set_text("edited queued message", cx));
        chat.send_inner(cx);
    });
    wait_for(cx, "queue edit admission", |_| {
        host.requests("send_message").len() == 2
    });
    let edited = host.requests("send_message")[1].clone();
    assert_eq!(edited.params[1]["text"], "edited queued message");
    assert_eq!(edited.params[1]["steer"], false);
    assert_eq!(edited.params[1]["queueId"], "q1");
    host.reply(&edited, Ok(json!("run-1")));
    wait_for(cx, "queue edit acknowledgement", |cx| {
        chat.update(cx, |chat, _| !chat.send_pending())
    });
}

#[gpui::test]
fn uploaded_prompt_waits_for_unknown_text_receipt_without_replaying_text(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    start_upload(&chat, cx, &host);
    type_followup(&chat, cx, "possibly received", false);
    wait_for(cx, "text admission", |_| {
        host.requests("send_message").len() == 1
    });
    let text = host.requests("send_message")[0].clone();
    host.finish_upload();
    wait_prepared(&chat, cx);
    host.reply(
        &text,
        Err("Send outcome unknown. Synthetic lost acknowledgement.".into()),
    );
    wait_for(cx, "receipt query", |_| {
        host.requests("send_outcome").len() == 1
    });
    let receipt = host.requests("send_outcome")[0].clone();
    assert_eq!(receipt.params, json!(text.send_id.as_ref().unwrap()));
    assert_eq!(host.requests("send_message").len(), 1);
    host.reply(
        &receipt,
        Ok(serde_json::to_value(Outcome::Pending).unwrap()),
    );
    wait_for(cx, "pending receipt retained", |cx| {
        chat.update(cx, |chat, _| {
            !chat.checking_sends
                && chat
                    .unresolved_sends
                    .values()
                    .any(UnresolvedSend::awaiting_receipt)
        })
    });
    assert_eq!(
        host.requests("send_message").len(),
        1,
        "Pending authorizes neither replay nor the prepared prompt"
    );
    chat.update(cx, |chat, cx| chat.check_unresolved_sends(cx));
    wait_for(cx, "same receipt queried again", |_| {
        host.requests("send_outcome").len() == 2
    });
    let resolved = host.requests("send_outcome")[1].clone();
    assert_eq!(resolved.params, receipt.params);
    host.reply(
        &resolved,
        Ok(serde_json::to_value(Outcome::Finished(Ok(json!("run-1")))).unwrap()),
    );
    wait_for(cx, "prepared prompt admitted after receipt", |_| {
        host.requests("send_message").len() == 2
    });
    let file_send = host.requests("send_message")[1].clone();
    assert_eq!(file_send.params[1]["text"], "with file");
    assert_ne!(file_send.send_id, text.send_id);
    assert_eq!(
        host.requests("send_message")
            .iter()
            .filter(|request| request.send_id == text.send_id)
            .count(),
        1
    );
    host.reply(&file_send, Ok(json!("run-1")));
    wait_for(cx, "uploaded send settled", |cx| {
        chat.update(cx, |chat, _| chat.attachment_uploads.is_empty())
    });
}

#[gpui::test]
fn cancelling_prepared_upload_before_handoff_never_dispatches_its_prompt(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    start_upload(&chat, cx, &host);
    type_followup(&chat, cx, "keep this text", false);
    wait_for(cx, "text admission", |_| {
        host.requests("send_message").len() == 1
    });
    let text = host.requests("send_message")[0].clone();
    host.finish_upload();
    wait_prepared(&chat, cx);
    chat.update(cx, |chat, cx| {
        let (id, upload) = chat
            .selected_upload()
            .expect("prepared upload remains cancellable");
        assert!(!upload.fence.handed_off());
        let id = id.to_owned();
        chat.cancel_attachment_send(&id, cx);
    });
    wait_for(cx, "upload cancellation RPC", |_| {
        host.requests("cancel_attachment_upload").len() == 1
    });
    wait_for(cx, "cancelled draft restored", |cx| {
        chat.update(cx, |chat, cx| {
            chat.attachment_uploads.is_empty()
                && chat.draft_attachments.len() == 1
                && chat.composer_text(cx).as_deref() == Some("with file")
        })
    });
    host.reply(&text, Ok(json!("run-1")));
    wait_for(cx, "newer text acknowledgement", |cx| {
        chat.update(cx, |chat, _| !chat.send_pending())
    });
    assert_eq!(
        host.requests("send_message").len(),
        1,
        "a cancelled prepared upload never hands off after the other send settles"
    );
    chat.update(cx, |chat, _| {
        assert!(
            chat.sending_previews
                .values()
                .all(|preview| preview.prepared().is_none())
        );
        assert!(chat.draft_attachments[0].committed.is_none());
    });
}

#[gpui::test]
fn uploaded_prompt_waits_for_history_recovery_before_admission(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    start_upload(&chat, cx, &host);
    chat.update(cx, |chat, _| {
        chat.host_recovery.unavailable = true;
        chat.runtime_error = Some("Connected. Refreshing task history…".into());
    });
    host.finish_upload();
    wait_prepared(&chat, cx);
    assert!(host.requests("send_message").is_empty());
    chat.update(cx, |chat, cx| {
        // The recovery snapshot installs these states together before the
        // production completion callback dispatches prepared uploads.
        chat.host_recovery.unavailable = false;
        chat.runtime_error = None;
        chat.dispatch_prepared_uploads(cx);
    });
    wait_for(cx, "admission after history recovery", |_| {
        host.requests("send_message").len() == 1
    });
    let sent = host.requests("send_message")[0].clone();
    assert_eq!(sent.params[1]["text"], "with file");
    assert_eq!(sent.params[1]["attachments"].as_array().unwrap().len(), 1);
    chat.update(cx, |chat, cx| chat.dispatch_prepared_uploads(cx));
    host.reply(&sent, Ok(json!("run-1")));
    wait_for(cx, "settled upload send", |cx| {
        chat.update(cx, |chat, _| !chat.send_pending())
    });
    assert_eq!(host.requests("send_message").len(), 1);
}

#[gpui::test]
fn sign_out_ignores_preference_failure_but_preserves_runtime_failure(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
    crate::settings::install_test_settings(crate::settings::AppSettings::default());
    // No settings sink exists, so the queued presentation edit cannot flush.
    crate::settings::update_settings_and_wait(|settings| settings.theme = "dark".into());

    chat.update(cx, |chat, cx| chat.sign_out(cx));
    wait_for(cx, "runtime shutdown despite failed preferences", |_| {
        host.requests("stop_runtime").len() == 1
    });
    host.reply(
        &host.requests("stop_runtime")[0],
        Err("Synthetic runtime shutdown failure".into()),
    );
    wait_for(cx, "authoritative shutdown failure", |cx| {
        chat.update(cx, |chat, _| !chat.sign_out_pending)
    });
    chat.update(cx, |chat, _| {
        assert!(chat.accept_send_results);
        assert_eq!(
            chat.notice.as_ref().map(UiText::resolve).as_deref(),
            Some("Synthetic runtime shutdown failure")
        );
        chat.notice = None;
    });
    assert!(host.requests("logout_and_clear").is_empty());

    chat.update(cx, |chat, cx| chat.sign_out(cx));
    wait_for(cx, "second runtime shutdown", |_| {
        host.requests("stop_runtime").len() == 2
    });
    host.reply(
        &host.requests("stop_runtime")[1],
        Ok(json!({
            "running": false,
            "projectRoot": null,
            "model": null,
            "activeRuns": {}
        })),
    );
    wait_for(cx, "logout despite failed preferences", |cx| {
        host.requests("logout_and_clear").len() == 1
            && chat.update(cx, |chat, _| !chat.sign_out_pending)
    });
    chat.update(cx, |chat, _| {
        assert!(!chat.accept_send_results);
        assert!(chat.notice.is_none());
    });
    crate::settings::install_test_settings(crate::settings::AppSettings::default());
}

/// Chips carry their element id as their debug selector.
fn selector(id: &str) -> &'static str {
    Box::leak(id.to_owned().into_boxed_str())
}

/// The selector of the chip shown for a send.
fn chip_selector(sent: &ObservedRequest) -> &'static str {
    selector(&format!(
        "queue-chip-send-{}",
        sent.send_id.as_deref().unwrap()
    ))
}

fn queued_chip(id: &str, text: &str) -> AgentQueuedMessage {
    AgentQueuedMessage {
        queue_id: id.into(),
        message_id: id.into(),
        session_id: "s1".into(),
        text: text.into(),
        attachments: Vec::new(),
        created_ms: 0,
    }
}

/// The host's chip for a message with the file `UploadHost` stores.
fn with_file(mut chip: AgentQueuedMessage) -> AgentQueuedMessage {
    chip.attachments.push(maple_agent::agent::AgentAttachment {
        id: "0123456789abcdef0123456789abcdef".into(),
        name: "file.txt".into(),
        mime_type: "application/octet-stream".into(),
        source: "maple-attachment://0123456789abcdef0123456789abcdef".into(),
        size: 15,
        execution_path: "/synthetic-execution/file.txt".into(),
    });
    chip
}

/// The host's queue changed, delivered the way the event pump delivers it.
fn queue_changed(
    chat: &Entity<ChatScreen>,
    cx: &mut gpui::VisualTestContext,
    items: Vec<AgentQueuedMessage>,
) {
    chat.update(cx, |chat, cx| {
        chat.handle_service_event(
            AgentServiceEvent::Run {
                session_id: "s1".into(),
                run_id: "run-1".into(),
                event: maple_agent::agent::AgentRunEvent::QueueChanged(
                    maple_agent::agent::AgentDesktopQueueSnapshot { revision: 1, items },
                ),
            },
            cx,
        )
    });
}

fn redraw(chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext) {
    chat.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
}

/// A chip's last action, Remove, inside its right padding.
fn remove_button(chip: gpui::Bounds<gpui::Pixels>) -> gpui::Point<gpui::Pixels> {
    gpui::point(chip.right() - px(23.), chip.center().y)
}

/// Send `text` while run-1 works with steering off. Returns its request,
/// its chip's element id and where the chip rests once it has risen in.
fn send_queued(
    chat: &Entity<ChatScreen>,
    cx: &mut gpui::VisualTestContext,
    host: &UploadHost,
    text: &str,
) -> (ObservedRequest, &'static str, gpui::Bounds<gpui::Pixels>) {
    type_followup(chat, cx, text, false);
    wait_for(cx, "queued admission", |_| {
        host.requests("send_message").len() == 1
    });
    let sent = host.requests("send_message")[0].clone();
    assert_eq!(sent.params[1]["steer"], false);
    let chip = chip_selector(&sent);
    redraw(chat, cx);
    let entering = cx
        .debug_bounds(chip)
        .expect("the chip shows before the host answers");
    cx.executor().advance_clock(motion::ENTER.duration * 2);
    redraw(chat, cx);
    let rest = cx.debug_bounds(chip).expect("the chip stays");
    assert!(entering.origin.y > rest.origin.y, "the chip rises in");
    (sent, chip, rest)
}

/// The host's chip took the sent chip's element: one chip, at rest, with
/// no second entrance.
fn assert_took_place(
    chat: &Entity<ChatScreen>,
    cx: &mut gpui::VisualTestContext,
    chip: &'static str,
    rest: gpui::Bounds<gpui::Pixels>,
) {
    redraw(chat, cx);
    let id = chat.update(cx, |chat, _| {
        assert!(chat.queued_sends().is_empty(), "the sent chip is gone");
        chat.queue.last().map(|chip| chip.id.clone())
    });
    let taken = selector(&id.expect("the host's chip shows"));
    assert_eq!(
        cx.debug_bounds(taken),
        Some(rest),
        "the host's chip does not rise in a second time"
    );
    assert_eq!(taken, chip, "the host's chip keeps the sent chip's element");
}

#[gpui::test]
fn queued_send_shows_its_chip_at_once_without_a_status_line(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    type_followup(&chat, cx, "queue this\nand this", false);
    wait_for(cx, "queued admission", |_| {
        host.requests("send_message").len() == 1
    });
    let sent = host.requests("send_message")[0].clone();
    assert_eq!(sent.params[1]["steer"], false);
    redraw(&chat, cx);
    let chip = chip_selector(&sent);
    let bounds = cx
        .debug_bounds(chip)
        .expect("the chip shows before the host answers");
    assert!(
        cx.debug_bounds("pending-send").is_none(),
        "no status line under the transcript"
    );
    chat.update(cx, |chat, cx| {
        assert!(chat.send_pending(), "admission still gates the next send");
        assert!(chat.composer_text(cx).unwrap().is_empty());
        let sends = chat.queued_sends();
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].preview.as_ref(), "queue this");
    });
    // Its actions wait for the host's chip.
    cx.simulate_click(remove_button(bounds), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(host.requests("cancel_queued_message").is_empty());
    host.reply(&sent, Ok(json!("run-1")));
    wait_for(cx, "queue acknowledgement", |cx| {
        chat.update(cx, |chat, _| !chat.send_pending())
    });
}

#[gpui::test]
fn hosts_chip_after_the_reply_takes_the_sent_chips_place(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    let (sent, chip, rest) = send_queued(&chat, cx, &host, "queue this");
    host.reply(&sent, Ok(json!("run-1")));
    wait_for(cx, "queue acknowledgement", |cx| {
        chat.update(cx, |chat, _| !chat.send_pending())
    });
    redraw(&chat, cx);
    assert_eq!(
        cx.debug_bounds(chip),
        Some(rest),
        "the chip stays until the host's chip arrives"
    );
    queue_changed(&chat, cx, vec![queued_chip("q1", "queue this")]);
    assert_took_place(&chat, cx, chip, rest);
    chat.update(cx, |chat, _| assert!(chat.sending_previews.is_empty()));
    // Its actions work now.
    cx.simulate_click(remove_button(rest), gpui::Modifiers::default());
    wait_for(cx, "remove request", |_| {
        host.requests("cancel_queued_message").len() == 1
    });
    assert_eq!(
        host.requests("cancel_queued_message")[0].params,
        json!(["user", "s1", "q1"])
    );
}

#[gpui::test]
fn hosts_chip_before_the_reply_takes_the_sent_chips_place(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    queue_changed(&chat, cx, vec![queued_chip("q0", "queued earlier")]);
    let (sent, chip, rest) = send_queued(&chat, cx, &host, "queue this");
    queue_changed(
        &chat,
        cx,
        vec![
            queued_chip("q0", "queued earlier"),
            queued_chip("q1", "queue this"),
        ],
    );
    assert_took_place(&chat, cx, chip, rest);
    assert!(cx.debug_bounds("pending-send").is_none());
    chat.update(cx, |chat, _| {
        assert!(chat.send_pending(), "the reply still gates the next send");
    });
    host.reply(&sent, Ok(json!("run-1")));
    wait_for(cx, "queue acknowledgement", |cx| {
        chat.update(cx, |chat, _| chat.sending_previews.is_empty())
    });
    redraw(&chat, cx);
    assert_eq!(cx.debug_bounds(chip), Some(rest));
    chat.update(cx, |chat, _| assert_eq!(chat.queue.len(), 2));
}

#[gpui::test]
fn reply_naming_a_new_run_drops_the_sent_chip(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    let (sent, chip, _) = send_queued(&chat, cx, &host, "queue this");
    // run-1 ended before the host took the message: it started run-2.
    host.reply(&sent, Ok(json!("run-2")));
    wait_for(cx, "acknowledgement", |cx| {
        chat.update(cx, |chat, _| !chat.send_pending())
    });
    redraw(&chat, cx);
    assert!(cx.debug_bounds(chip).is_none(), "it never joined the queue");
    chat.update(cx, |chat, _| {
        assert!(chat.sending_previews.is_empty());
        assert_eq!(chat.active_runs["s1"], "run-2");
    });
}

#[gpui::test]
fn failed_queued_send_drops_its_chip_and_restores_the_text(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    let (sent, chip, _) = send_queued(&chat, cx, &host, "queue this");
    host.reply(&sent, Err("Synthetic queue refusal".into()));
    wait_for(cx, "failed send", |cx| {
        chat.update(cx, |chat, _| !chat.send_pending())
    });
    redraw(&chat, cx);
    assert!(cx.debug_bounds(chip).is_none());
    chat.update(cx, |chat, cx| {
        assert!(chat.sending_previews.is_empty());
        assert_eq!(chat.composer_text(cx).as_deref(), Some("queue this"));
    });
}

#[gpui::test]
fn steering_send_shows_no_queued_chip(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    chat.update(cx, |chat, _| chat.steer_active_run_messages = true);
    type_followup(&chat, cx, "steer this", false);
    wait_for(cx, "steering admission", |_| {
        host.requests("send_message").len() == 1
    });
    let sent = host.requests("send_message")[0].clone();
    assert_eq!(sent.params[1]["steer"], true);
    redraw(&chat, cx);
    let chip = chip_selector(&sent);
    assert!(cx.debug_bounds(chip).is_none());
    assert!(
        cx.debug_bounds("pending-send").is_some(),
        "a steer keeps its status line"
    );
    chat.update(cx, |chat, _| assert!(chat.queued_sends().is_empty()));
    host.reply(&sent, Ok(json!("run-1")));
    wait_for(cx, "steering acknowledgement", |cx| {
        chat.update(cx, |chat, _| !chat.send_pending())
    });
}

#[gpui::test]
fn queued_send_with_files_shows_its_chip_once_they_upload(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    start_upload(&chat, cx, &host);
    redraw(&chat, cx);
    chat.update(cx, |chat, _| {
        assert!(
            chat.queued_sends().is_empty(),
            "no chip while its files upload"
        )
    });
    // Another client queues the same message meanwhile.
    let other = with_file(queued_chip("qx", "with file"));
    queue_changed(&chat, cx, vec![other.clone()]);
    host.finish_upload();
    wait_for(cx, "admission after the upload", |_| {
        host.requests("send_message").len() == 1
    });
    let sent = host.requests("send_message")[0].clone();
    assert_eq!(sent.params[1]["steer"], false);
    let chip = chip_selector(&sent);
    redraw(&chat, cx);
    assert!(
        cx.debug_bounds(chip).is_some(),
        "the chip shows as the message goes"
    );
    cx.executor().advance_clock(motion::ENTER.duration * 2);
    redraw(&chat, cx);
    let rest = cx.debug_bounds(chip).expect("the chip stays");
    queue_changed(
        &chat,
        cx,
        vec![other, with_file(queued_chip("q1", "with file"))],
    );
    assert_took_place(&chat, cx, chip, rest);
    host.reply(&sent, Ok(json!("run-1")));
    wait_for(cx, "queue acknowledgement", |cx| {
        chat.update(cx, |chat, _| chat.sending_previews.is_empty())
    });
}

#[gpui::test]
fn run_ending_before_the_host_has_the_message_drops_its_chip(cx: &mut TestAppContext) {
    let host = UploadHost::new();
    let (chat, cx) = chat_window(&host, cx);
    let (sent, chip, _) = send_queued(&chat, cx, &host, "queue this");
    // run-1 ends before the host takes the message, which starts run-2.
    chat.update(cx, |chat, cx| {
        chat.handle_service_event(
            AgentServiceEvent::Run {
                session_id: "s1".into(),
                run_id: "run-1".into(),
                event: maple_agent::agent::AgentRunEvent::Finished(
                    maple_agent::agent::AgentRunTerminal::Completed,
                ),
            },
            cx,
        )
    });
    redraw(&chat, cx);
    assert!(
        cx.debug_bounds(chip).is_none(),
        "the chip goes with the run it waited behind"
    );
    assert!(
        cx.debug_bounds("pending-send").is_some(),
        "the message shows as sending instead"
    );
    host.reply(&sent, Ok(json!("run-2")));
    wait_for(cx, "acknowledgement", |cx| {
        chat.update(cx, |chat, _| chat.sending_previews.is_empty())
    });
}
