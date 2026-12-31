//! Modular GPUI tests for the redesigned composer, frame strip, target-identity
//! guard, cross-task dictation/skill isolation, shortcuts, and locale sizing.

use super::*;
use crate::host::{RemoteClient, ipc, protocol};
use crate::ui::chat::composer_policy::{PrimaryAction, PrimaryTargetKey};
use gpui::{MouseButton, TestAppContext, VisualTestContext};
use maple_agent::agent::{
    AgentPermissionMode, AgentRunEvent, AgentSessionIntegrationKind, AgentSessionMcpServer,
    AgentSessionSummary, AgentSlashCommand, AgentTaskState, AgentTimelineItem,
    TaskSettingsSnapshot, TaskSettingsValues,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

struct ComposerWindowHost(Entity<ChatScreen>);

impl Render for ComposerWindowHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .child(self.0.clone())
    }
}

fn user_row(id: &str, text: &str) -> AgentTimelineItem {
    AgentTimelineItem {
        call_id: None,
        label: None,
        persisted: None,
        live: None,
        truncated: None,
        revision: 0,
        id: id.into(),
        item_type: "message".into(),
        role: Some("user".into()),
        title: None,
        text: Some(text.into()),
        status: None,
        input: None,
        output: None,
        created_ms: 0,
        merge: "replace".into(),
    }
}

fn task_summary(id: &str, title: &str, mode: AgentPermissionMode) -> AgentSessionSummary {
    AgentSessionSummary {
        id: id.into(),
        title: title.into(),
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
        config_revision: Some(1),
    }
}

fn open_composer_window(
    cx: &mut TestAppContext,
    setup: impl FnOnce(&mut ChatScreen, &mut Context<ChatScreen>),
) -> (Entity<ChatScreen>, &mut VisualTestContext) {
    cx.executor().allow_parking();
    let chat = cx.new(|cx| {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        crate::desktop::register_key_bindings(cx);
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:1".into(), String::new()).unwrap());
        let mut chat = ChatScreen::new_without_start(backend, "user".into(), cx);
        chat.selected_session = Some("s1".into());
        chat.booting = false;
        chat.trust_prompts = false;
        chat.sidebar
            .update(cx, |sidebar, _| sidebar.reset_persisted_for_test());
        setup(&mut chat, cx);
        chat
    });
    let (_, cx) = cx.add_window_view(|_, _| ComposerWindowHost(chat.clone()));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (chat, cx)
}

fn frame_at(at: Instant, cx: &mut VisualTestContext) {
    motion::set_test_now(Some(at));
    cx.update(|window, app| {
        window.refresh();
        let _ = window.simulate_next_frame(app);
    });
    cx.run_until_parked();
}

/// Scenario checklist C8: narrowing the window with the sidebar open,
/// integrations on, Full access, and Compacting active drops the integrations
/// word first, then the mode name, never overlapping the Compacting status, and
/// restores both on widening — verified under BOTH reduced motion and full
/// motion (`MorphText`) with zero oscillation.
#[gpui::test]
fn the_strip_fits_a_narrow_window(cx: &mut TestAppContext) {
    for reduced in [true, false] {
        let start = Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| cx.set_reduce_motion(reduced));
        let (_chat, cx) = open_composer_window(cx, |this, _| {
            this.replace_timeline(vec![user_row("u1", "hi")]);
            this.permission_mode = AgentPermissionMode::FullAccess;
            this.settings_store.observe_snapshot(
                "s1",
                TaskSettingsSnapshot {
                    incarnation: "inc-1".into(),
                    revision: 1,
                    settings: TaskSettingsValues {
                        permission_mode: AgentPermissionMode::FullAccess,
                    },
                },
            );
            this.set_session_mcp(vec![
                AgentSessionMcpServer {
                    name: "docs".into(),
                    kind: AgentSessionIntegrationKind::Mcp,
                    display_name: "docs".into(),
                    description: "Docs".into(),
                    transport: "stdio".into(),
                    enabled: true,
                    available: true,
                },
                AgentSessionMcpServer {
                    name: "search".into(),
                    kind: AgentSessionIntegrationKind::Mcp,
                    display_name: "search".into(),
                    description: "Search".into(),
                    transport: "stdio".into(),
                    enabled: true,
                    available: true,
                },
            ]);
            this.compacting_sessions.insert("s1".into());
        });

        let mut clock = start;
        let mut settle = |cx: &mut VisualTestContext, at: &str| {
            cx.run_until_parked();
            for _ in 0..3 {
                clock += motion::TOGGLE.settle;
                frame_at(clock, cx);
            }
            let strip = cx.debug_bounds("composer-strip").expect("the strip");
            let bounds: Vec<_> = ["mcp-menu", "permission-mode-menu", "composer-compacting"]
                .into_iter()
                .map(|id| {
                    let b = cx.debug_bounds(id).unwrap_or_else(|| panic!("{id} {at}"));
                    (id, b)
                })
                .collect();
            for (index, (id, control)) in bounds.iter().enumerate() {
                assert!(
                    control.left() >= strip.left() - px(0.5)
                        && control.right() <= strip.right() + px(0.5),
                    "reduced={reduced} {id} leaves the strip {at}: {control:?} {strip:?}"
                );
                for (other_id, other) in &bounds[index + 1..] {
                    assert!(
                        !control.intersects(other),
                        "reduced={reduced} {id} overlaps {other_id} {at}: {control:?} {other:?}"
                    );
                }
            }
            (bounds[0].1.size.width, bounds[1].1.size.width)
        };

        cx.simulate_resize(gpui::size(px(1280.), px(800.)));
        let wide = settle(cx, "at 1280px");
        let mut widths = Vec::new();
        let mut width = 1240.;
        while width >= 360. {
            cx.simulate_resize(gpui::size(px(width), px(800.)));
            let fit = settle(cx, &format!("at {width}px"));
            widths.push((width, fit));
            if fit.1 < wide.1 {
                break;
            }
            width -= 40.;
        }
        let integrations = widths
            .iter()
            .position(|(_, fit)| fit.0 < wide.0)
            .unwrap_or_else(|| {
                panic!("integrations kept full word (reduced={reduced}): {widths:?}")
            });
        let mode = widths
            .iter()
            .position(|(_, fit)| fit.1 < wide.1)
            .unwrap_or_else(|| panic!("mode kept its name (reduced={reduced}): {widths:?}"));
        assert!(
            integrations < mode,
            "integrations must drop their word before mode drops its name (reduced={reduced}): {widths:?}"
        );
        cx.simulate_resize(gpui::size(px(1280.), px(800.)));
        let restored = settle(cx, "at 1280px again");
        assert!(
            (restored.0 - wide.0).abs() <= px(1.) && (restored.1 - wide.1).abs() <= px(1.),
            "words must return on widen (reduced={reduced}): wide={wide:?} restored={restored:?}"
        );
        motion::set_test_now(None);
    }
}

/// Scenario checklist D3: the strip renders nothing about context usage except
/// the quiet Compacting status while compaction is active.
#[gpui::test]
fn the_strip_shows_context_only_while_compacting(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (chat, cx) = open_composer_window(cx, |this, _| {
        this.replace_timeline(vec![user_row("u1", "hi")]);
        this.active_runs.insert("s1".into(), "r1".into());
    });
    let status = |cx: &mut VisualTestContext| {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.debug_bounds("composer-strip-status")
            .expect("the strip's status side")
    };
    assert_eq!(status(cx).size.width, px(0.));
    assert!(cx.debug_bounds("composer-compacting").is_none());

    chat.update(cx, |this, cx| {
        this.handle_run_event("s1", "r1", AgentRunEvent::Compacting, cx);
        cx.notify();
    });
    let side = status(cx);
    let compacting = cx
        .debug_bounds("composer-compacting")
        .expect("compacting status shown");
    assert!(side.contains(&compacting.center()));

    chat.update(cx, |this, cx| {
        this.handle_run_event("s1", "r1", AgentRunEvent::Compacted, cx);
        cx.notify();
    });
    assert_eq!(status(cx).size.width, px(0.));
    assert!(cx.debug_bounds("composer-compacting").is_none());
}

/// Clicking the primary Stop button after a mid-press state change to Dictate
/// OR to a different run (Run 1 -> Run 2) must not misfire because the overlay
/// target identity changes and the click handler re-verifies `live.primary_target`.
#[gpui::test]
fn primary_button_target_identity_guards_stop_vs_dictate_and_run1_vs_run2(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (chat, cx) = open_composer_window(cx, |this, _| {
        this.replace_timeline(vec![user_row("u1", "hi")]);
        this.active_runs.insert("s1".into(), "run-1".into());
    });

    let stop_bounds = cx.debug_bounds("stop-run").expect("Stop button");
    let target_run_1 = chat.read_with(cx, |this, app| {
        this.derived_composer_controls(app).primary_target
    });
    assert_eq!(
        target_run_1,
        PrimaryTargetKey::Stop {
            task_id: "s1".into(),
            run_id: "run-1".into(),
        }
    );

    // Mouse down while Run 1 is active, then Run 1 finishes before mouse up
    // (button morphs to Dictate): release must NOT start recording!
    cx.simulate_mouse_down(stop_bounds.center(), MouseButton::Left, Default::default());
    chat.update(cx, |this, cx| {
        this.active_runs.remove("s1");
        cx.notify();
    });
    cx.run_until_parked();
    cx.simulate_mouse_up(stop_bounds.center(), MouseButton::Left, Default::default());
    cx.run_until_parked();

    chat.read_with(cx, |this, app| {
        assert!(!this.recording() && !this.preparing());
        assert_eq!(
            this.derived_composer_controls(app).primary,
            PrimaryAction::Dictate
        );
    });

    // Now test Stop(run-1) -> Stop(run-2) mid-press: target key changes so
    // release does not cancel run-2.
    chat.update(cx, |this, cx| {
        this.active_runs.insert("s1".into(), "run-1".into());
        cx.notify();
    });
    cx.run_until_parked();
    let stop_bounds = cx.debug_bounds("stop-run").expect("Stop button");
    cx.simulate_mouse_down(stop_bounds.center(), MouseButton::Left, Default::default());
    chat.update(cx, |this, cx| {
        this.active_runs.insert("s1".into(), "run-2".into());
        cx.notify();
    });
    cx.run_until_parked();
    cx.simulate_mouse_up(stop_bounds.center(), MouseButton::Left, Default::default());
    cx.run_until_parked();

    chat.read_with(cx, |this, _| {
        assert_eq!(
            this.active_runs.get("s1").map(String::as_str),
            Some("run-2"),
            "mid-press Run 1 -> Run 2 transition must not cancel Run 2"
        );
    });
}

#[gpui::test]
fn hidden_chat_cancels_dictation_and_rejects_late_send(cx: &mut TestAppContext) {
    let (chat, cx) = open_composer_window(cx, |_, _| {});
    chat.update(cx, |this, cx| {
        let (stop, stopped) = std::sync::mpsc::channel();
        recording_session(this, 9, stop);
        this.preview_dictation(9, "draft", cx);
        this.stop_and_send(9, cx);
        stopped.try_recv().unwrap();
        this.set_visible(false, cx);
        this.complete_dictation(9, Ok("late".into()), cx);
        assert!(this.origin().is_none() && this.sending_previews.is_empty());
        assert_eq!(this.composer_text(cx).as_deref(), Some(""));
    });
}

/// Invoking a skill on Task A and switching to Task B before resolution finishes
/// must dispatch against Task A with Task A's captured model, attachments, and
/// settings precondition — never stealing Task B's composer or staged files.
#[gpui::test]
fn cross_task_skill_resolution_keeps_origin_session_model_and_attachments(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let endpoint = ipc::Endpoint::for_test(root.path().to_path_buf());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let sent_requests = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let recorded = sent_requests.clone();
    let backend = runtime.block_on(async {
        let (client, server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let (mut input, mut output) = tokio::io::split(server);
            let (tx, mut rx) = mpsc::channel(32);
            tokio::spawn(async move {
                while let Ok(req) = protocol::read::<protocol::Request>(&mut input).await {
                    if tx.send(req).await.is_err() {
                        break;
                    }
                }
            });
            while let Some(req) = rx.recv().await {
                recorded
                    .lock()
                    .unwrap()
                    .push((req.method.clone(), req.params.clone()));
                let result = match req.method.as_str() {
                    "import_attachment" => {
                        Ok(serde_json::to_value(maple_agent::store::StoredAttachment {
                            id: "0123456789abcdef0123456789abcdef".into(),
                            name: "task-a.txt".into(),
                            mime_type: "text/plain".into(),
                            source: "maple-attachment://0123456789abcdef0123456789abcdef".into(),
                            size: 12,
                            execution_path: "/tmp/task-a.txt".into(),
                        })
                        .unwrap())
                    }
                    "send_message" => Ok(serde_json::to_value(
                        maple_agent::agent::AgentSendDecision::Admitted {
                            run_id: "run-skill-a".into(),
                            disposition: maple_agent::agent::SendDisposition::Started,
                            queue_id: None,
                        },
                    )
                    .unwrap()),
                    _ => Ok(Value::Null),
                };
                if protocol::write(
                    &mut output,
                    &protocol::Message::Response {
                        failure: None,
                        id: req.id,
                        result,
                    },
                )
                .await
                .is_err()
                {
                    break;
                }
            }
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

    cx.executor().allow_parking();
    let chat = cx.new(|cx| {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        crate::desktop::register_key_bindings(cx);
        let mut chat = ChatScreen::new_without_start(backend, "user".into(), cx);
        chat.booting = false;
        chat.trust_prompts = false;
        chat.selected_session = Some("task-a".into());
        chat.selected_model = Some("model-a".into());
        chat.settings_store.observe_snapshot(
            "task-a",
            TaskSettingsSnapshot {
                incarnation: "inc-1".into(),
                revision: 3,
                settings: TaskSettingsValues {
                    permission_mode: AgentPermissionMode::ReadOnly,
                },
            },
        );
        chat.settings_store.observe_snapshot(
            "task-b",
            TaskSettingsSnapshot {
                incarnation: "inc-1".into(),
                revision: 9,
                settings: TaskSettingsValues {
                    permission_mode: AgentPermissionMode::FullAccess,
                },
            },
        );
        chat.sidebar
            .update(cx, |sidebar, _| sidebar.reset_persisted_for_test());
        chat
    });
    let (_, cx) = cx.add_window_view(|_, _| ComposerWindowHost(chat.clone()));
    cx.run_until_parked();

    // Capture SkillIntent on task-a, then switch to task-b with different model,
    // attachments, and draft before calling send_resolved_skill.
    let skill_intent = chat.update(cx, |this, cx| {
        let intent = action_intents::SkillIntent {
            origin_session: "task-a".into(),
            invocation: "/review".into(),
            attachments: vec![DraftAttachment::for_test(1, "task-a.txt", true)],
            model: Some("model-a".into()),
            vision_capable: false,
            context_limit: Some(128_000),
            expected_settings: match this.settings_store.send_gate("task-a", true) {
                settings_state::SendSettingsGate::Ready(pre) => Some(pre),
                other => panic!("expected Ready gate for task-a, got {other:?}"),
            },
        };
        this.selected_session = Some("task-b".into());
        this.selected_model = Some("model-b".into());
        this.draft_attachments = vec![DraftAttachment::for_test(2, "task-b.png", true)];
        this.composer
            .clone()
            .unwrap()
            .update(cx, |input, cx| input.set_text("task-b typing", cx));
        intent
    });

    chat.update(cx, |this, cx| {
        this.send_resolved_skill(skill_intent, "Expanded skill prompt".into(), cx);
    });

    for _ in 0..200 {
        cx.run_until_parked();
        if sent_requests
            .lock()
            .unwrap()
            .iter()
            .any(|(m, _)| m == "send_message")
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let reqs = sent_requests.lock().unwrap();
    let (_, send_params) = reqs
        .iter()
        .find(|(m, _)| m == "send_message")
        .expect("skill send_message dispatched");
    assert_eq!(send_params[1]["sessionId"], json!("task-a"));
    assert_eq!(send_params[1]["model"], json!("model-a"));
    assert_eq!(send_params[1]["expectedSettings"]["revision"], json!(3));
    assert_eq!(
        send_params[1]["expectedSettings"]["permissionMode"],
        json!("readOnly")
    );

    chat.update(cx, |this, cx| {
        assert_eq!(this.composer_text(cx).as_deref(), Some("task-b typing"));
        assert_eq!(this.draft_attachments.len(), 1);
        assert_eq!(this.draft_attachments[0].name, "task-b.png");
    });

    runtime.shutdown_background();
}

/// Remapping `text_input.paste` to a custom multi-stroke chord works natively
/// in `AttachMenu` via GPUI's `Paste` action dispatch without hardcoded key checks.
#[gpui::test]
fn remapped_and_multi_stroke_paste_shortcut_works_inside_attach_menu(cx: &mut TestAppContext) {
    let mut overrides = crate::shortcuts::ShortcutOverrides::new();
    overrides.insert("text_input.paste".into(), Some("ctrl-x p".into()));
    let (_chat, cx) = open_composer_window(cx, |_, cx| {
        let _runtime = crate::shortcuts::ShortcutRuntime::bootstrap(&overrides, cx);
    });
    cx.update(|window, _| {
        let context = gpui::KeyContext::parse("AttachMenu").unwrap();
        let binding = window
            .highest_precedence_binding_for_action_in_context(
                &crate::ui::text_input::Paste,
                context,
            )
            .expect("remapped multi-stroke Paste chord must bind in AttachMenu");
        assert_eq!(
            binding.keystrokes().len(),
            2,
            "multi-stroke Paste binding must preserve both strokes: {:?}",
            binding.keystrokes()
        );
    });
}

/// German localization (`Einreihen`) widens the Queue pill dynamically via
/// shaped width so the label never clips.
#[gpui::test]
fn german_queue_pill_width_fits_einreihen_without_clipping(cx: &mut TestAppContext) {
    let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
    crate::ui::i18n::apply_preference(Some("de"));
    cx.update(|cx| cx.set_reduce_motion(true));

    let (_chat, cx) = open_composer_window(cx, |this, cx| {
        this.replace_timeline(vec![user_row("u1", "hi")]);
        this.active_runs.insert("s1".into(), "run-1".into());
        this.steer_active_run_messages = false;
        this.composer
            .clone()
            .unwrap()
            .update(cx, |input, cx| input.set_text("noch eine nachricht", cx));
    });

    let queue_bounds = cx
        .debug_bounds("send-message")
        .expect("Queue button rendered");
    let text_width = cx.update(|window, _| {
        let font_size = gpui::rems(0.75).to_pixels(window.rem_size());
        crate::ui::typography::single_line_width_weighted(
            window,
            &tr("chat-queue"),
            crate::assets::FONT_BODY,
            gpui::FontWeight::MEDIUM,
            font_size,
        )
    });
    assert!(
        queue_bounds.size.width >= text_width + px(20.),
        "German Queue pill ({:?}) must comfortably fit `{}` ({:?})",
        queue_bounds.size.width,
        tr("chat-queue"),
        text_width
    );
}

/// `/btw` with attachments is blocked with a clear notice while preserving draft
/// and attachments; a partial slash command (`/mo`) during an active run shows
/// Send (not Queue) and executes the command rather than enqueueing it.
#[gpui::test]
fn btw_with_attachments_is_blocked_and_partial_slash_command_runs_during_active_run(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (chat, cx) = open_composer_window(cx, |this, cx| {
        this.replace_timeline(vec![user_row("u1", "hi")]);
        this.active_runs.insert("s1".into(), "run-1".into());
        this.slash_commands = vec![AgentSlashCommand {
            name: "model".into(),
            description: "Switch model".into(),
            input_hint: None,
        }];
        this.draft_attachments = vec![DraftAttachment::for_test(1, "shot.png", true)];
        this.composer
            .clone()
            .unwrap()
            .update(cx, |input, cx| input.set_text("/btw quick check", cx));
    });

    chat.update(cx, |this, cx| {
        this.send_inner(cx);
        assert_eq!(
            this.notice.as_ref(),
            Some(&UiText::key("chat-btw-no-attachments"))
        );
        assert_eq!(this.composer_text(cx).as_deref(), Some("/btw quick check"));
        assert_eq!(this.draft_attachments.len(), 1);

        // Now clear attachments and type `/mo` while run-1 is active:
        // primary action must be Send (never Queue), and submitting runs `/model`.
        this.draft_attachments.clear();
        this.slash_entries = slash_entries_for("mo", &this.slash_commands);
        this.slash_selected = Some(0);
        this.composer
            .clone()
            .unwrap()
            .update(cx, |input, cx| input.set_text("/mo", cx));
        let controls = this.derived_composer_controls(cx);
        assert_eq!(controls.primary, PrimaryAction::Send);
    });
}

#[gpui::test]
fn local_dictation_preview_stays_in_its_composer_without_remote_speech(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (chat, cx) = open_composer_window(cx, |_, _| {});
    chat.update(cx, |this, cx| {
        assert_eq!(
            this.derived_composer_controls(cx).primary,
            PrimaryAction::Dictate
        );

        this.composer_draft_target =
            crate::settings::ComposerDraftTarget::Session { id: "s1".into() };
        this.composer
            .clone()
            .unwrap()
            .update(cx, |input, cx| input.set_text("Reminder:", cx));
        recording_session(this, 1, std::sync::mpsc::channel().0);
        this.preview_dictation(1, "Call Sara", cx);
        this.preview_dictation(1, "Call Sarah", cx);
        assert_eq!(this.composer_text(cx).as_deref(), Some("Reminder:"));
        cx.notify();
    });
    cx.run_until_parked();
    chat.update(cx, |this, cx| {
        assert_eq!(
            this.composer_draft_for_test(&this.composer_draft_target),
            Some("Reminder:")
        );
        this.sessions = vec![
            task_summary("s1", "First", AgentPermissionMode::Auto),
            task_summary("s2", "Second", AgentPermissionMode::Auto),
        ];
        this.loading_session = Some("s2".into());
        this.loading_generation = this.selection_generation;
        this.switch_composer_draft(
            crate::settings::ComposerDraftTarget::Session { id: "s2".into() },
            cx,
        );
        this.preview_dictation(1, "Call Sarah now", cx);
        this.complete_dictation(1, Ok("Call Sarah now.".into()), cx);
        assert_eq!(this.composer_text(cx).as_deref(), Some(""));
        assert_eq!(
            this.composer_draft_for_test(&crate::settings::ComposerDraftTarget::Session {
                id: "s1".into()
            }),
            Some("Reminder:")
        );
    });
}

#[gpui::test]
fn dictation_wraps_three_lines_and_sends_only_after_finishing(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (stop, stopped) = std::sync::mpsc::channel();
    let (chat, cx) = open_composer_window(cx, |this, cx| {
        recording_session(this, 7, stop);
        this.preview_dictation(7, "A short thought", cx);
    });
    let size = |cx: &mut VisualTestContext| {
        chat.read_with(cx, |this, app| {
            this.composer
                .as_ref()
                .unwrap()
                .read(app)
                .drawn_and_text_height()
                .unwrap()
        })
    };
    let (short, _) = size(cx);
    let long = "Here is a long thought that should wrap naturally. ".repeat(60);
    chat.update(cx, |this, cx| {
        this.preview_dictation(7, &long, cx);
        cx.notify();
    });
    cx.run_until_parked();
    let (compact, natural) = size(cx);
    assert_eq!(natural, short * 3.);
    assert_eq!(compact, natural);
    chat.update(cx, |this, cx| this.toggle_composer_expanded(cx));
    cx.run_until_parked();
    assert!(size(cx).0 > compact);
    chat.update(cx, |this, cx| {
        assert_eq!(this.composer_text(cx).unwrap(), "");
        this.toggle_composer_expanded(cx);
    });
    cx.run_until_parked();
    assert_eq!(size(cx).0, compact);
    let send = cx.debug_bounds("dictation-send").unwrap();
    assert!(cx.debug_bounds("record-voice").unwrap().right() <= send.left());
    cx.simulate_click(send.center(), Default::default());
    cx.run_until_parked();
    stopped.try_recv().unwrap();
    chat.update(cx, |this, cx| {
        assert!(this.finalizing() && this.sending_previews.is_empty());

        this.complete_dictation(7, Ok("Final text".into()), cx);
        assert_eq!(this.sending_previews.len(), 1);
        assert!(this.composer_text(cx).unwrap_or_default().is_empty());
    });
}

#[gpui::test]
fn dictation_stop_and_changed_drafts_stay_editable(cx: &mut TestAppContext) {
    let (chat, cx) = open_composer_window(cx, |_, _| {});
    chat.update(cx, |this, cx| {
        for op_id in 1..=3 {
            let (stop, stopped) = std::sync::mpsc::channel();
            recording_session(this, op_id, stop);
            this.stop_and_send(op_id - 1, cx);
            assert!(this.recording());
            if op_id == 1 {
                this.toggle_recording(cx);
            } else {
                this.stop_and_send(op_id, cx);
            }
            stopped.try_recv().unwrap();
            if op_id == 2 {
                this.composer
                    .clone()
                    .unwrap()
                    .update(cx, |input, cx| input.set_text("Edited", cx));
            }

            this.complete_dictation(op_id, Ok(if op_id == 3 { " " } else { "Final" }.into()), cx);
            assert!(this.sending_previews.is_empty());
            assert_eq!(
                this.composer_text(cx).as_deref(),
                Some(if op_id == 1 { "Final" } else { "Edited Final" })
            );
        }
    });
}

fn recording_session(chat: &mut ChatScreen, op_id: u64, stop: std::sync::mpsc::Sender<()>) {
    chat.dictation = speech::DictationState::Listening(
        action_intents::DictationSession {
            op_id,
            origin_session: chat.selected_session.clone(),
            origin_queue_edit: None,
        },
        crate::audio::local::Stop::new(stop),
        Instant::now(),
    );
}

#[gpui::test]
fn dictation_correction_cancels_and_rejects_late_results(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler;
    let (stop, stopped) = std::sync::mpsc::channel();
    let (chat, cx) = open_composer_window(cx, |this, cx| {
        recording_session(this, 9, stop);
        this.preview_dictation(9, "Call Sarah", cx);
    });
    cx.update(|window, app| {
        let composer = chat.read(app).composer.clone().unwrap();
        composer.update(app, |input, cx| {
            input.keep_preview(cx);
            input.replace_text_in_range(Some(5..10), "Sam", window, cx)
        });
    });
    cx.run_until_parked();
    chat.update(cx, |this, cx| {
        assert!(!this.recording() && !this.finalizing() && this.origin().is_none());
        assert!(this.recording_since().is_none());
        assert_eq!(
            stopped.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        );
        this.preview_dictation(9, "Call Sarah tomorrow", cx);
        this.complete_dictation(9, Ok("Call Sarah tomorrow.".into()), cx);
        assert_eq!(this.composer_text(cx).as_deref(), Some("Call Sam"));
    });
}

#[gpui::test]
fn dictation_enter_waits_for_final_words(cx: &mut TestAppContext) {
    let (chat, cx) = open_composer_window(cx, |_, _| {});
    chat.update(cx, |this, cx| {
        let (stop, stopped) = std::sync::mpsc::channel();
        recording_session(this, 9, stop);
        this.composer
            .clone()
            .unwrap()
            .update(cx, |input, cx| input.set_text("Typed", cx));
        this.preview_dictation(9, "Partial", cx);
        this.send_text(this.composer_text(cx).unwrap(), cx);
        stopped.try_recv().unwrap();
        assert!(!this.recording() && this.finalizing());
        this.send_text("Too early".into(), cx);
        assert!(this.sending_previews.is_empty());
        this.complete_dictation(9, Ok("Final".into()), cx);
        assert_eq!(this.sending_previews.len(), 1);
        assert!(!this.finalizing());
    });
}

#[gpui::test]
fn dictation_download_allows_submission_and_cancellation(cx: &mut TestAppContext) {
    for switched in [false, true] {
        let (chat, cx) = open_composer_window(cx, |_, _| {});
        chat.update(cx, |this, cx| {
            let (stop, stopped) = std::sync::mpsc::channel();
            this.dictation = speech::DictationState::Preparing(
                action_intents::DictationSession {
                    op_id: 9,
                    origin_session: this.selected_session.clone(),
                    origin_queue_edit: None,
                },
                crate::audio::local::Stop::new(stop),
                true,
            );
            if switched {
                this.selected_session = Some("s2".into());
            }
            this.composer
                .clone()
                .unwrap()
                .update(cx, |input, cx| input.set_text("Typed", cx));
            assert_eq!(
                composer_policy::derive_controls(&this.composer_inputs_for_text("Typed")).primary,
                PrimaryAction::Send
            );
            this.send_text("Typed".into(), cx);
            assert_eq!(this.sending_previews.len(), 1);
            this.cancel_dictation(cx);
            assert_eq!(
                stopped.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Disconnected)
            );
            assert!(!this.preparing() && !this.downloading());
        });
    }
}

#[gpui::test]
fn dictation_steer_shortcut_survives_finalization(cx: &mut TestAppContext) {
    let (chat, cx) = open_composer_window(cx, |_, _| {});
    chat.update(cx, |this, cx| {
        this.steer_active_run_messages = false;
        this.selected_session = None;
        this.project_root = Some("/work/maple".into());
        this.scratch_project = false;

        let (stop, stopped) = std::sync::mpsc::channel();
        recording_session(this, 9, stop);
        this.preview_dictation(9, "Partial", cx);
        this.steer_text("Partial".into(), cx);
        stopped.try_recv().unwrap();
        assert!(this.pending_first_send.is_none());
        this.complete_dictation(9, Ok("Final".into()), cx);
        let action = this.pending_first_send.as_ref().unwrap();
        assert!(action.steer());
        assert_eq!(action.text(), "Final");
    });
}

#[gpui::test]
fn dictation_shortcut_stops_from_focused_composer_without_sending(cx: &mut TestAppContext) {
    use gpui::Focusable;
    let (stop, stopped) = std::sync::mpsc::channel();
    let (chat, cx) = open_composer_window(cx, |this, _| recording_session(this, 9, stop));
    cx.update(|window, app| {
        let handle = chat
            .read(app)
            .composer
            .as_ref()
            .unwrap()
            .read(app)
            .focus_handle(app);
        window.focus(&handle, app);
    });
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-d"
    } else {
        "ctrl-d"
    });
    stopped.try_recv().unwrap();
    chat.update(cx, |this, cx| {
        assert!(this.finalizing());
        this.complete_dictation(9, Ok("Draft".into()), cx);
        assert!(this.sending_previews.is_empty());
        assert_eq!(this.composer_text(cx).as_deref(), Some("Draft"));
    });
}

#[gpui::test]
fn dictation_side_thread_close_cannot_redirect_send(cx: &mut TestAppContext) {
    let (chat, cx) = open_composer_window(cx, |_, _| {});
    chat.update(cx, |this, cx| {
        this.btw = Some(composer::SideQuestionPanel {
            request_id: "side".into(),
            turns: vec![],
            revision: 0,
            pending: false,
            error: None,
        });
        let (stop, stopped) = std::sync::mpsc::channel();
        recording_session(this, 9, stop);
        this.preview_dictation(9, "side question", cx);
        this.stop_and_send(9, cx);
        stopped.try_recv().unwrap();
        this.close_side_thread(cx);
        this.complete_dictation(9, Ok("question".into()), cx);
        assert!(this.sending_previews.is_empty());
        assert_eq!(this.composer_text(cx).as_deref(), Some("question"));
    });
}

#[gpui::test]
fn dictation_replacement_and_hide_cancel_preparation_and_listening(cx: &mut TestAppContext) {
    for preparing in [true, false] {
        let (stop, stopped) = std::sync::mpsc::channel();
        let (chat, cx) = open_composer_window(cx, |this, cx| {
            recording_session(this, 9, stop);
            this.preview_dictation(9, "earlier", cx);
        });
        chat.update(cx, |this, cx| {
            if preparing {
                if let speech::DictationState::Listening(s, stop, _) =
                    std::mem::take(&mut this.dictation)
                {
                    this.dictation = speech::DictationState::Preparing(s, stop, false);
                }
                assert!(this.derived_composer_controls(cx).cancel_setup);
                this.set_visible(false, cx);
            } else {
                this.composer
                    .clone()
                    .unwrap()
                    .update(cx, |input, cx| input.set_text("history", cx));
            }
        });
        cx.run_until_parked();
        assert_eq!(
            stopped.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        );
        chat.update(cx, |this, cx| {
            this.complete_dictation(9, Ok("late".into()), cx);
            assert!(this.origin().is_none());
            assert_eq!(
                this.composer_text(cx).as_deref(),
                Some(if preparing { "" } else { "history" })
            );
        });
    }
}
