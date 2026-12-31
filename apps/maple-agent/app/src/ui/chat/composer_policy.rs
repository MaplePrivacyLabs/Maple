//! Pure composer presentation and submit-policy derivation.
//!
//! Zero GPUI dependency. Both rendering (`composer.rs`) and interaction
//! handlers (`send_inner`, Enter, Cmd+Enter, Application Vim) read from this
//! single module so the primary button, placeholder, disabled state, and
//! keyboard/click actions can never diverge.

/// Which composer controls are currently visible for keyboard/Application Vim
/// navigation (derived purely from inputs; replaces stale render booleans).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct VisibleControls {
    pub add: bool,
    pub model: bool,
    pub dictate: bool,
    pub stop_send: bool,
    pub integrations: bool,
    pub mode: bool,
}

pub(super) const COMPOSER_PLACEHOLDER_NEW: &str = "chat-composer-placeholder";
pub(super) const COMPOSER_PLACEHOLDER_REPLY: &str = "chat-composer-placeholder-reply";
pub(super) const COMPOSER_PLACEHOLDER_QUEUE: &str = "chat-composer-placeholder-queue";
pub(super) const SIDE_THREAD_PLACEHOLDER: &str = "chat-side-thread-placeholder";
pub(super) const QUEUE_EDIT_PLACEHOLDER: &str = "chat-queue-edit-placeholder";

/// What the composer's round primary button currently represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PrimaryAction {
    Dictate,
    Recording,
    Send,
    Steer,
    Queue,
    Stop,
    Busy,
    Idle,
}

/// Target identity bound to the clickable primary-button overlay.
///
/// Keying the clickable element on BOTH the role and its concrete target
/// `(task_id, run_id)` / `(task_id, draft_generation)` / `recording_op_id`
/// prevents both `Stop -> Dictate` AND `Stop(Run 1) -> Stop(Run 2)` or
/// `Stop(Task A) -> Stop(Task B)` accidental mid-press misfires.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum PrimaryTargetKey {
    Dictate {
        task_id: Option<String>,
    },
    Recording {
        op_id: u64,
    },
    Send {
        task_id: Option<String>,
        draft_generation: u64,
    },
    Steer {
        task_id: String,
        run_id: String,
        draft_generation: u64,
    },
    Queue {
        task_id: String,
        run_id: String,
        draft_generation: u64,
    },
    Stop {
        task_id: String,
        run_id: String,
    },
    None,
}

/// How the user triggered composer submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SubmitTrigger {
    Enter,
    SteerShortcut,
    PrimaryButton,
}

/// Classification of the live draft text at render or submit time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DraftKind {
    Empty,
    SideQuestion {
        question: String,
        explicit_btw: bool,
    },
    /// Partial slash token with an open slash palette completion (e.g. `/mo` -> `model`).
    PaletteCommand {
        name: String,
        needs_task: bool,
    },
    /// Complete built-in or project skill `/command`.
    SlashCommand {
        name: String,
        args: String,
        is_skill: bool,
        needs_task: bool,
    },
    PlainMessage,
}

impl DraftKind {
    /// Commands and side questions that execute immediately rather than
    /// queueing behind an active chat run. Skills and plain messages wait or
    /// queue behind the run.
    pub(super) fn runs_immediately_during_active_run(&self) -> bool {
        match self {
            Self::SideQuestion { .. } => true,
            Self::PaletteCommand { name, .. } => !is_run_queued_command(name),
            Self::SlashCommand { is_skill, .. } => !*is_skill,
            Self::Empty | Self::PlainMessage => false,
        }
    }

    /// True when executing this draft requires task configuration/settings
    /// admission on the host (plain messages, skills, `/compact`). Local UI
    /// commands (`/new`, `/model`, `/pin`, `/help`) and `/btw` do not invoke
    /// task tools.
    pub(super) fn requires_task_settings(&self) -> bool {
        match self {
            Self::PlainMessage => true,
            Self::SlashCommand { is_skill, name, .. } => *is_skill || name == "compact",
            Self::PaletteCommand { name, .. } => name == "compact" || is_run_queued_command(name),
            Self::Empty | Self::SideQuestion { .. } => false,
        }
    }
}

fn is_run_queued_command(name: &str) -> bool {
    !matches!(name, "compact" | "new" | "pin" | "model" | "btw" | "help")
}

/// Parse a `/command` token (`name`, `args`), returning `None` for filesystem
/// paths like `/usr/bin` or plain text.
pub(super) fn parse_slash_command(text: &str) -> Option<(&str, &str)> {
    let body = text.strip_prefix('/')?;
    let (name, args) = match body.split_once(char::is_whitespace) {
        Some((name, args)) => (name, args.trim()),
        None => (body, ""),
    };
    (!name.is_empty() && !name.contains('/')).then_some((name, args))
}

/// Whether `name` is a built-in command or known project skill that requires a
/// task to exist first.
pub(super) fn command_needs_task(name: &str, is_skill: bool) -> bool {
    matches!(name, "compact" | "btw") || is_skill
}

/// Classify live draft text using the exact same rules for both render
/// presentation and submit dispatch.
pub(super) fn classify_draft_text(
    text: &str,
    side_thread_open: bool,
    palette_command: Option<&str>,
    is_skill_command: impl Fn(&str) -> bool,
) -> DraftKind {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return DraftKind::Empty;
    }

    if let Some(rest) = trimmed.strip_prefix("/btw")
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        return DraftKind::SideQuestion {
            question: rest.trim().to_owned(),
            explicit_btw: true,
        };
    }

    if side_thread_open && !trimmed.starts_with('/') {
        return DraftKind::SideQuestion {
            question: trimmed.to_owned(),
            explicit_btw: false,
        };
    }

    if let Some(command) = palette_command {
        let is_skill = is_skill_command(command);
        return DraftKind::PaletteCommand {
            name: command.to_owned(),
            needs_task: command_needs_task(command, is_skill),
        };
    }

    if let Some((name, args)) = parse_slash_command(trimmed) {
        let is_builtin = matches!(name, "compact" | "new" | "pin" | "model" | "btw" | "help");
        let is_skill = !is_builtin && is_skill_command(name);
        if is_builtin || is_skill {
            return DraftKind::SlashCommand {
                name: name.to_owned(),
                args: args.to_owned(),
                is_skill,
                needs_task: command_needs_task(name, is_skill),
            };
        }
    }

    DraftKind::PlainMessage
}

/// Why the composer cannot currently submit a normal message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DisabledReason {
    LoadingSession,
    HostUnavailable,
    Booting,
    CreatingTask,
    Sending,
    Compacting,
    ThinkingSaving,
    ModeChangePending,
    RemoteUpdateRequired,
    PendingQuestion,
    AttachmentsPreparing,
    DictationBusy,
}

/// All state required to derive the composer's controls and submit behavior.
#[derive(Debug, Clone)]
pub(super) struct ComposerInputs {
    pub selected_session: Option<String>,
    pub active_run_id: Option<String>,
    pub draft_generation: u64,
    pub draft_kind: DraftKind,
    pub has_text: bool,
    pub has_attachments: bool,
    pub attachments_ready: bool,
    pub side_thread_open: bool,
    pub editing_queue_id: Option<String>,
    pub steer_active_run_messages: bool,
    pub audio_transcription_available: bool,
    pub recording: bool,
    pub recording_op_id: Option<u64>,
    pub recording_starting: bool,
    pub downloading: bool,
    pub transcribing: bool,
    pub loading_session: bool,
    pub host_unavailable: bool,
    pub booting: bool,
    pub session_setup_pending: bool,
    pub send_pending: bool,
    pub is_compacting: bool,
    pub thinking_saving: bool,
    pub mode_change_pending: bool,
    pub remote_task_settings_unsupported: bool,
    pub has_pending_question: bool,
}

/// Single derived presentation model read by the composer renderer, button
/// click handlers, and Application Vim navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ComposerControls {
    pub primary: PrimaryAction,
    pub primary_target: PrimaryTargetKey,
    pub mic_aside_shown: bool,
    pub cancel_setup: bool,
    pub listening_row_shown: bool,
    pub placeholder_key: &'static str,
    pub status_label_key: &'static str,
    pub busy_status_shown: bool,
    pub disabled_reason: Option<DisabledReason>,
    pub visible_controls: VisibleControls,
}

/// Pure derivation of every visual and interactive state of the composer.
pub(super) fn derive_controls(inputs: &ComposerInputs) -> ComposerControls {
    let running = inputs.active_run_id.is_some();
    let pending_create = inputs.selected_session.is_none() && inputs.session_setup_pending;
    let dictation_busy = inputs.transcribing || inputs.recording_starting;
    let listening_row_shown = inputs.recording || inputs.transcribing;
    let drafting = inputs.has_text || inputs.has_attachments;

    let placeholder_key = if inputs.editing_queue_id.is_some() {
        QUEUE_EDIT_PLACEHOLDER
    } else if inputs.side_thread_open {
        SIDE_THREAD_PLACEHOLDER
    } else if running {
        COMPOSER_PLACEHOLDER_QUEUE
    } else if inputs.selected_session.is_some() {
        COMPOSER_PLACEHOLDER_REPLY
    } else {
        COMPOSER_PLACEHOLDER_NEW
    };

    let status_label_key = if inputs.transcribing {
        "chat-transcribing"
    } else if inputs.recording_starting {
        "chat-dictate"
    } else if inputs.booting {
        "chat-starting"
    } else if inputs.loading_session {
        "chat-opening-task"
    } else if inputs.is_compacting {
        "chat-compacting"
    } else if pending_create {
        "chat-creating-task"
    } else if inputs.has_attachments && !inputs.attachments_ready {
        "chat-files-preparing"
    } else {
        "chat-sending"
    };

    let busy_status_shown =
        inputs.booting || inputs.loading_session || pending_create || inputs.send_pending;

    // Determine whether submitting the current draft is blocked.
    let disabled_reason = if inputs.loading_session {
        Some(DisabledReason::LoadingSession)
    } else if inputs.host_unavailable {
        Some(DisabledReason::HostUnavailable)
    } else if inputs.booting {
        Some(DisabledReason::Booting)
    } else if pending_create {
        Some(DisabledReason::CreatingTask)
    } else if inputs.is_compacting {
        Some(DisabledReason::Compacting)
    } else if inputs.send_pending {
        Some(DisabledReason::Sending)
    } else if inputs.thinking_saving {
        Some(DisabledReason::ThinkingSaving)
    } else if dictation_busy {
        Some(DisabledReason::DictationBusy)
    } else if inputs.has_pending_question
        && !matches!(inputs.draft_kind, DraftKind::SideQuestion { .. })
    {
        Some(DisabledReason::PendingQuestion)
    } else if inputs.has_attachments && !inputs.attachments_ready {
        Some(DisabledReason::AttachmentsPreparing)
    } else if inputs.remote_task_settings_unsupported && inputs.draft_kind.requires_task_settings()
    {
        Some(DisabledReason::RemoteUpdateRequired)
    } else if inputs.mode_change_pending && inputs.draft_kind.requires_task_settings() {
        Some(DisabledReason::ModeChangePending)
    } else {
        None
    };

    let asks_now = inputs.draft_kind.runs_immediately_during_active_run();
    let can_send = disabled_reason.is_none() && drafting;

    let primary = if inputs.recording {
        PrimaryAction::Recording
    } else if dictation_busy {
        PrimaryAction::Busy
    } else if running && !inputs.booting && !pending_create && !inputs.is_compacting && !drafting {
        PrimaryAction::Stop
    } else if can_send {
        if running && !asks_now {
            if inputs.steer_active_run_messages && inputs.editing_queue_id.is_none() {
                PrimaryAction::Steer
            } else {
                PrimaryAction::Queue
            }
        } else {
            PrimaryAction::Send
        }
    } else if matches!(
        disabled_reason,
        Some(
            DisabledReason::ModeChangePending
                | DisabledReason::RemoteUpdateRequired
                | DisabledReason::PendingQuestion
        )
    ) && drafting
    {
        // Draft is present, waiting on a pending mode save / question / remote update:
        // render disabled Send arrow rather than spinner or mic.
        PrimaryAction::Idle
    } else if drafting || busy_status_shown || inputs.is_compacting {
        PrimaryAction::Busy
    } else if inputs.audio_transcription_available && !inputs.host_unavailable {
        PrimaryAction::Dictate
    } else {
        PrimaryAction::Idle
    };

    let primary_target = match primary {
        PrimaryAction::Dictate => PrimaryTargetKey::Dictate {
            task_id: inputs.selected_session.clone(),
        },
        PrimaryAction::Recording => PrimaryTargetKey::Recording {
            op_id: inputs.recording_op_id.unwrap_or(0),
        },
        PrimaryAction::Send => PrimaryTargetKey::Send {
            task_id: inputs.selected_session.clone(),
            draft_generation: inputs.draft_generation,
        },
        PrimaryAction::Steer => match (&inputs.selected_session, &inputs.active_run_id) {
            (Some(task_id), Some(run_id)) => PrimaryTargetKey::Steer {
                task_id: task_id.clone(),
                run_id: run_id.clone(),
                draft_generation: inputs.draft_generation,
            },
            _ => PrimaryTargetKey::None,
        },
        PrimaryAction::Queue => match (&inputs.selected_session, &inputs.active_run_id) {
            (Some(task_id), Some(run_id)) => PrimaryTargetKey::Queue {
                task_id: task_id.clone(),
                run_id: run_id.clone(),
                draft_generation: inputs.draft_generation,
            },
            _ => PrimaryTargetKey::None,
        },
        PrimaryAction::Stop => match (&inputs.selected_session, &inputs.active_run_id) {
            (Some(task_id), Some(run_id)) => PrimaryTargetKey::Stop {
                task_id: task_id.clone(),
                run_id: run_id.clone(),
            },
            _ => PrimaryTargetKey::None,
        },
        PrimaryAction::Busy | PrimaryAction::Idle => PrimaryTargetKey::None,
    };

    let can_record = inputs.audio_transcription_available
        && !inputs.send_pending
        && !pending_create
        && !inputs.host_unavailable
        && !inputs.booting
        && !inputs.loading_session;
    let mic_aside_shown = can_record
        && (drafting || primary == PrimaryAction::Stop)
        && !listening_row_shown
        && !inputs.recording_starting;

    let dictation_control_visible = can_record
        && (mic_aside_shown
            || matches!(primary, PrimaryAction::Dictate | PrimaryAction::Recording));

    let visible_controls = VisibleControls {
        add: !listening_row_shown,
        model: !listening_row_shown,
        dictate: dictation_control_visible,
        stop_send: inputs.recording
            && disabled_reason.is_none()
            && !inputs.has_pending_question
            && !inputs.mode_change_pending,
        integrations: true,
        mode: true,
    };

    ComposerControls {
        primary,
        primary_target,
        mic_aside_shown,
        cancel_setup: inputs.recording_starting || inputs.downloading,
        listening_row_shown,
        placeholder_key,
        status_label_key,
        busy_status_shown,
        disabled_reason,
        visible_controls,
    }
}

/// Specific reason a submit attempt was blocked, mapped cleanly to a localized
/// notice (or silent no-op when the header already explains why).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SubmitBlockedReason {
    Silent,
    Booting,
    CreatingTask,
    Compacting,
    ThinkingSaving,
    ModeChangePending,
    RemoteUpdateRequired,
    AttachmentsPreparing,
    BtwWithAttachments,
    EmptySideQuestion,
}

impl SubmitBlockedReason {
    pub(super) fn notice_key(self) -> Option<&'static str> {
        match self {
            Self::Silent => None,
            Self::Booting => Some("chat-runtime-starting"),
            Self::CreatingTask => Some("chat-task-creating"),
            Self::Compacting => Some("chat-compacting-wait"),
            Self::ThinkingSaving => Some("chat-thinking-still-saving"),
            Self::ModeChangePending => Some("chat-mode-wait-before-send"),
            Self::RemoteUpdateRequired => Some("runtime-error-remote-task-settings-unsupported"),
            Self::AttachmentsPreparing => Some("chat-files-preparing"),
            Self::BtwWithAttachments => Some("chat-btw-no-attachments"),
            Self::EmptySideQuestion => Some("chat-btw-question"),
        }
    }
}

/// Exact action the composer should take when the user submits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SubmitDecision {
    Blocked(SubmitBlockedReason),
    /// Focus and unfold the pending question card rather than silently
    /// swallowing Enter or queueing a message behind a blocked turn.
    RedirectToQuestion,
    AskSideQuestion {
        question: String,
    },
    RunCommand {
        command_text: String,
        from_palette: bool,
    },
    SendMessage {
        text: String,
        steer: bool,
    },
    EditQueued {
        queue_id: String,
        text: String,
        steer: bool,
    },
}

/// Pure submit resolver using the live text string at dispatch time so a
/// keypress or click never acts on stale render-cached booleans.
pub(super) fn resolve_submit(
    inputs: &ComposerInputs,
    trigger: SubmitTrigger,
    live_text: &str,
    palette_command: Option<&str>,
    is_skill_command: impl Fn(&str) -> bool,
) -> SubmitDecision {
    if inputs.loading_session || inputs.host_unavailable {
        return SubmitDecision::Blocked(SubmitBlockedReason::Silent);
    }
    if inputs.thinking_saving {
        return SubmitDecision::Blocked(SubmitBlockedReason::ThinkingSaving);
    }
    if inputs.booting {
        return SubmitDecision::Blocked(SubmitBlockedReason::Booting);
    }
    if inputs.selected_session.is_none() && inputs.session_setup_pending {
        return SubmitDecision::Blocked(SubmitBlockedReason::CreatingTask);
    }

    let draft_kind = classify_draft_text(
        live_text,
        inputs.side_thread_open,
        palette_command,
        is_skill_command,
    );

    if let DraftKind::SideQuestion { question, .. } = &draft_kind {
        if inputs.has_attachments {
            return SubmitDecision::Blocked(SubmitBlockedReason::BtwWithAttachments);
        }
        if inputs.selected_session.is_none() && question.is_empty() {
            return SubmitDecision::Blocked(SubmitBlockedReason::EmptySideQuestion);
        }
        return SubmitDecision::AskSideQuestion {
            question: question.clone(),
        };
    }

    if inputs.has_pending_question {
        return SubmitDecision::RedirectToQuestion;
    }

    if matches!(draft_kind, DraftKind::Empty) && !inputs.has_attachments {
        return SubmitDecision::Blocked(SubmitBlockedReason::Silent);
    }

    if inputs.has_attachments && !inputs.attachments_ready {
        return SubmitDecision::Blocked(SubmitBlockedReason::AttachmentsPreparing);
    }

    if draft_kind.requires_task_settings() {
        if inputs.is_compacting {
            return SubmitDecision::Blocked(SubmitBlockedReason::Compacting);
        }
        if inputs.remote_task_settings_unsupported {
            return SubmitDecision::Blocked(SubmitBlockedReason::RemoteUpdateRequired);
        }
        if inputs.mode_change_pending {
            return SubmitDecision::Blocked(SubmitBlockedReason::ModeChangePending);
        }
    }

    match draft_kind {
        DraftKind::PaletteCommand { name, .. } => SubmitDecision::RunCommand {
            command_text: format!("/{name}"),
            from_palette: true,
        },
        DraftKind::SlashCommand { .. } => SubmitDecision::RunCommand {
            command_text: live_text.trim().to_owned(),
            from_palette: false,
        },
        DraftKind::PlainMessage | DraftKind::Empty => {
            let steer_requested = matches!(trigger, SubmitTrigger::SteerShortcut);
            if let Some(queue_id) = inputs.editing_queue_id.clone() {
                SubmitDecision::EditQueued {
                    queue_id,
                    text: live_text.to_owned(),
                    steer: steer_requested,
                }
            } else {
                SubmitDecision::SendMessage {
                    text: live_text.to_owned(),
                    steer: steer_requested,
                }
            }
        }
        DraftKind::SideQuestion { .. } => unreachable!("handled above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_inputs() -> ComposerInputs {
        ComposerInputs {
            selected_session: Some("t1".to_owned()),
            active_run_id: None,
            draft_generation: 1,
            draft_kind: DraftKind::Empty,
            has_text: false,
            has_attachments: false,
            attachments_ready: true,
            side_thread_open: false,
            editing_queue_id: None,
            steer_active_run_messages: false,
            audio_transcription_available: true,
            recording: false,
            recording_op_id: None,
            recording_starting: false,
            downloading: false,
            transcribing: false,
            loading_session: false,
            host_unavailable: false,
            booting: false,
            session_setup_pending: false,
            send_pending: false,
            is_compacting: false,
            thinking_saving: false,
            mode_change_pending: false,
            remote_task_settings_unsupported: false,
            has_pending_question: false,
        }
    }

    #[test]
    fn dictation_controls_respect_submission_gates() {
        let mut input = base_inputs();
        input.send_pending = true;
        input.has_text = true;
        let controls = derive_controls(&input);
        assert!(!controls.mic_aside_shown && !controls.visible_controls.dictate);
        input.send_pending = false;
        input.recording = true;
        assert!(derive_controls(&input).visible_controls.stop_send);
        for i in 0..5 {
            input.host_unavailable = i == 0;
            input.mode_change_pending = i == 1;
            input.has_pending_question = i == 2;
            input.is_compacting = i == 3;
            input.send_pending = i == 4;
            assert!(!derive_controls(&input).visible_controls.stop_send);
        }
    }

    #[test]
    fn partial_slash_command_while_running_shows_send_and_runs_command_not_queue() {
        let mut inputs = base_inputs();
        inputs.active_run_id = Some("run-1".to_owned());
        inputs.has_text = true;
        inputs.draft_kind = classify_draft_text("/mo", false, Some("model"), |_| false);

        let controls = derive_controls(&inputs);
        assert_eq!(controls.primary, PrimaryAction::Send);

        let decision = resolve_submit(&inputs, SubmitTrigger::Enter, "/mo", Some("model"), |_| {
            false
        });
        assert_eq!(
            decision,
            SubmitDecision::RunCommand {
                command_text: "/model".to_owned(),
                from_palette: true,
            }
        );
    }

    #[test]
    fn btw_with_attachments_blocks_instead_of_silently_dropping_attachments() {
        let mut inputs = base_inputs();
        inputs.has_text = true;
        inputs.has_attachments = true;
        inputs.draft_kind = classify_draft_text("/btw what is this?", false, None, |_| false);

        let decision = resolve_submit(
            &inputs,
            SubmitTrigger::Enter,
            "/btw what is this?",
            None,
            |_| false,
        );
        assert_eq!(
            decision,
            SubmitDecision::Blocked(SubmitBlockedReason::BtwWithAttachments)
        );
        assert_eq!(
            SubmitBlockedReason::BtwWithAttachments.notice_key(),
            Some("chat-btw-no-attachments")
        );
    }

    #[test]
    fn pending_question_disables_send_button_and_redirects_enter_to_question() {
        let mut inputs = base_inputs();
        inputs.has_pending_question = true;
        inputs.has_text = true;
        inputs.draft_kind = DraftKind::PlainMessage;

        let controls = derive_controls(&inputs);
        assert_eq!(controls.primary, PrimaryAction::Idle);
        assert_eq!(
            controls.disabled_reason,
            Some(DisabledReason::PendingQuestion)
        );

        assert_eq!(
            resolve_submit(&inputs, SubmitTrigger::Enter, "hello", None, |_| false),
            SubmitDecision::RedirectToQuestion
        );

        // Side question still works while a question is waiting (without attachments).
        inputs.draft_kind = classify_draft_text("/btw quick check", false, None, |_| false);
        assert_eq!(derive_controls(&inputs).primary, PrimaryAction::Send);
        assert_eq!(
            resolve_submit(
                &inputs,
                SubmitTrigger::Enter,
                "/btw quick check",
                None,
                |_| { false }
            ),
            SubmitDecision::AskSideQuestion {
                question: "quick check".to_owned(),
            }
        );
    }

    #[test]
    fn primary_target_key_distinguishes_stop_runs_and_stop_vs_dictate() {
        let mut run1 = base_inputs();
        run1.active_run_id = Some("run-1".to_owned());
        let c1 = derive_controls(&run1);
        assert_eq!(c1.primary, PrimaryAction::Stop);

        let mut run2 = base_inputs();
        run2.active_run_id = Some("run-2".to_owned());
        let c2 = derive_controls(&run2);
        assert_eq!(c2.primary, PrimaryAction::Stop);
        assert_ne!(
            c1.primary_target, c2.primary_target,
            "Stop(run-1) and Stop(run-2) must have distinct target identities"
        );

        let idle = base_inputs();
        let c_idle = derive_controls(&idle);
        assert_eq!(c_idle.primary, PrimaryAction::Dictate);
        assert_ne!(
            c1.primary_target, c_idle.primary_target,
            "Stop and Dictate must have distinct target identities"
        );
    }

    #[test]
    fn manual_compaction_shows_busy_not_stop_or_queue_and_blocks_sends() {
        let mut inputs = base_inputs();
        inputs.is_compacting = true;

        let controls = derive_controls(&inputs);
        assert_eq!(controls.primary, PrimaryAction::Busy);
        assert_eq!(controls.status_label_key, "chat-compacting");
        assert!(!controls.busy_status_shown);

        inputs.has_text = true;
        inputs.draft_kind = DraftKind::PlainMessage;
        assert_eq!(
            resolve_submit(&inputs, SubmitTrigger::Enter, "hello", None, |_| false),
            SubmitDecision::Blocked(SubmitBlockedReason::Compacting)
        );
    }

    #[test]
    fn mode_change_pending_blocks_task_messages_but_allows_local_ui_commands() {
        let mut inputs = base_inputs();
        inputs.mode_change_pending = true;
        inputs.has_text = true;
        inputs.draft_kind = DraftKind::PlainMessage;

        let controls = derive_controls(&inputs);
        assert_eq!(controls.primary, PrimaryAction::Idle);
        assert_eq!(
            resolve_submit(&inputs, SubmitTrigger::Enter, "run tool", None, |_| false),
            SubmitDecision::Blocked(SubmitBlockedReason::ModeChangePending)
        );

        // Local UI command `/new` does not execute under task permissions.
        inputs.draft_kind = classify_draft_text("/new", false, None, |_| false);
        assert_eq!(derive_controls(&inputs).primary, PrimaryAction::Send);
        assert_eq!(
            resolve_submit(&inputs, SubmitTrigger::Enter, "/new", None, |_| false),
            SubmitDecision::RunCommand {
                command_text: "/new".to_owned(),
                from_palette: false,
            }
        );

        // Skill commands DO execute under task permissions, so they wait.
        inputs.draft_kind = classify_draft_text("/deploy", false, None, |n| n == "deploy");
        assert_eq!(derive_controls(&inputs).primary, PrimaryAction::Idle);
        assert_eq!(
            resolve_submit(&inputs, SubmitTrigger::Enter, "/deploy", None, |n| n
                == "deploy"),
            SubmitDecision::Blocked(SubmitBlockedReason::ModeChangePending)
        );
    }

    #[test]
    fn queue_edit_produces_edit_queued_and_keeps_queue_button_even_when_steer_default_is_on() {
        let mut inputs = base_inputs();
        inputs.active_run_id = Some("run-1".to_owned());
        inputs.steer_active_run_messages = true;
        inputs.editing_queue_id = Some("q-42".to_owned());
        inputs.has_text = true;
        inputs.draft_kind = DraftKind::PlainMessage;

        let controls = derive_controls(&inputs);
        assert_eq!(controls.primary, PrimaryAction::Queue);
        assert_eq!(controls.placeholder_key, QUEUE_EDIT_PLACEHOLDER);

        assert_eq!(
            resolve_submit(&inputs, SubmitTrigger::Enter, "updated", None, |_| false),
            SubmitDecision::EditQueued {
                queue_id: "q-42".to_owned(),
                text: "updated".to_owned(),
                steer: false,
            }
        );
        assert_eq!(
            resolve_submit(
                &inputs,
                SubmitTrigger::SteerShortcut,
                "updated",
                None,
                |_| { false }
            ),
            SubmitDecision::EditQueued {
                queue_id: "q-42".to_owned(),
                text: "updated".to_owned(),
                steer: true,
            }
        );
    }

    #[test]
    fn vim_controls_derive_purely_without_render_side_effects() {
        let mut inputs = base_inputs();
        let idle = derive_controls(&inputs);
        assert!(idle.visible_controls.dictate);
        assert!(idle.visible_controls.add);
        assert!(idle.visible_controls.model);
        assert!(!idle.mic_aside_shown);

        // Recording hides + and Model, keeps Dictate (on primary button).
        inputs.recording = true;
        inputs.recording_op_id = Some(9);
        let rec = derive_controls(&inputs);
        assert!(rec.listening_row_shown);
        assert!(!rec.visible_controls.add);
        assert!(!rec.visible_controls.model);
        assert!(rec.visible_controls.dictate);
        assert_eq!(rec.primary_target, PrimaryTargetKey::Recording { op_id: 9 });

        // Running with empty composer shows Stop + mic aside.
        inputs.recording = false;
        inputs.active_run_id = Some("r1".to_owned());
        let running = derive_controls(&inputs);
        assert_eq!(running.primary, PrimaryAction::Stop);
        assert!(running.mic_aside_shown);
        assert!(running.visible_controls.dictate);

        // No voice capability hides Dictate everywhere.
        inputs.audio_transcription_available = false;
        let no_voice = derive_controls(&inputs);
        assert!(!no_voice.mic_aside_shown);
        assert!(!no_voice.visible_controls.dictate);
    }
}
