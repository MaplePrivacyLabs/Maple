//! Pure scoped async action ownership and unified send-decision decoding.
//!
//! Zero GPUI dependency. Generic over the attachment payload type `A` so
//! production code uses `DraftAttachment` while pure unit tests run with plain
//! strings.
//!
//! Solves three structural bugs in one place:
//! 1. Cross-task skill completion can never steal the newly selected task's
//!    model, attachments, or composer text because `SkillIntent<A>` captures
//!    originating task state at submit time.
//! 2. Direct send replies, `recover_send`, and deferred `resolve_send` receipt
//!    queries all decode through [`decode_receipt_outcome`] /
//!    [`decode_send_decision`] so a recovered `Ok(AgentSendDecision::Rejected)`
//!    restores the user's draft, attachments, and queue edit instead of
//!    silently claiming the host received the message.
//! 3. Queue-edit rejections and failures restore both the edited text and the
//!    stashed composer draft cleanly.

#![allow(dead_code)] // Wired into ChatScreen, sending.rs, uploads.rs in Commit 8.

use maple_agent::agent::{
    AgentPermissionMode, AgentSendDecision, AgentSendMessageRequest, MessageAction,
    SendDisposition, SendRejectionReason, SettingsPrecondition, TaskSettingsSnapshot,
};

use crate::host::receipts::Outcome;

/// Saved queue-edit context so a rejected or failed queue-edit send can
/// restore the active queue edit cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct QueueEditRestore {
    pub queue_id: String,
    pub stashed_draft: String,
}

/// Immutable send intent captured at user submit time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ActionIntent<A> {
    pub send_id: String,
    pub origin_session: String,
    pub text: String,
    pub attachments: Vec<A>,
    pub model: Option<String>,
    pub vision_capable: bool,
    pub context_limit: Option<usize>,
    pub action: MessageAction,
    pub expected_settings: Option<SettingsPrecondition>,
    pub from_composer: bool,
    pub queue_edit_restore: Option<QueueEditRestore>,
}

impl<A> ActionIntent<A> {
    /// Build the wire `AgentSendMessageRequest` from this immutable intent and
    /// its uploaded attachment IDs. Keeps legacy `steer` and `queue_id` fields
    /// populated alongside the explicit `action` enum for consistent logging
    /// and test fixtures.
    pub(super) fn to_send_request(
        &self,
        uploaded_attachment_ids: Vec<String>,
    ) -> AgentSendMessageRequest {
        let (request_text, steer, queue_id) = match &self.action {
            MessageAction::Send | MessageAction::Enqueue => (self.text.clone(), false, None),
            MessageAction::Steer { .. } => (self.text.clone(), true, None),
            MessageAction::EditQueued { queue_id } => {
                (self.text.clone(), false, Some(queue_id.clone()))
            }
            MessageAction::SteerQueued { queue_id, .. } => {
                // SteerQueued identifies an existing queued item atomically;
                // leave text empty unless editing so another client's edit is
                // never clobbered.
                let text = if self.queue_edit_restore.is_some() {
                    self.text.clone()
                } else {
                    String::new()
                };
                (text, true, Some(queue_id.clone()))
            }
        };

        AgentSendMessageRequest {
            session_id: self.origin_session.clone(),
            text: request_text,
            model: self.model.clone(),
            context_limit: self.context_limit,
            vision_capable: self.vision_capable,
            steer,
            queue_id,
            attachments: uploaded_attachment_ids,
            expected_settings: self.expected_settings.clone(),
            action: Some(self.action.clone()),
        }
    }
}

/// Immutable context captured when the user invokes a `/skill` command, so
/// switching tasks while `resolve_slash_command` runs never steals the new
/// task's model, staged files, or composer text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SkillIntent<A> {
    pub origin_session: String,
    pub invocation: String,
    pub attachments: Vec<A>,
    pub model: Option<String>,
    pub vision_capable: bool,
    pub context_limit: Option<usize>,
    pub expected_settings: Option<SettingsPrecondition>,
}

impl<A> SkillIntent<A> {
    /// Convert the resolved skill prompt into an immutable [`ActionIntent`]
    /// bound strictly to `origin_session`.
    pub(super) fn into_action_intent(
        self,
        send_id: String,
        resolved_prompt: String,
        run_active_on_origin: bool,
        steer_active_run_messages: bool,
        active_run_id: Option<String>,
    ) -> ActionIntent<A> {
        let action = if run_active_on_origin {
            if steer_active_run_messages {
                MessageAction::Steer {
                    run_id: active_run_id,
                }
            } else {
                MessageAction::Enqueue
            }
        } else {
            MessageAction::Send
        };
        ActionIntent {
            send_id,
            origin_session: self.origin_session,
            text: resolved_prompt,
            attachments: self.attachments,
            model: self.model,
            vision_capable: self.vision_capable,
            context_limit: self.context_limit,
            action,
            expected_settings: self.expected_settings,
            // Skills clear the composer at invocation time, so a failed or
            // rejected send restores the user's invocation/attachments cleanly
            // only if the originating task is still open and empty.
            from_composer: true,
            queue_edit_restore: None,
        }
    }
}

/// What a draft's first send requested before its task existed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FirstSendAction {
    Message { text: String, steer: bool },
    Command(String),
    SideQuestion(String),
}

impl FirstSendAction {
    pub(super) fn text(&self) -> String {
        match self {
            Self::Message { text, .. } | Self::Command(text) => text.clone(),
            Self::SideQuestion(question) => format!("/btw {question}"),
        }
    }

    pub(super) fn steer(&self) -> bool {
        matches!(self, Self::Message { steer: true, .. })
    }
}

/// Coordinates new-task creation -> settling -> first send while dropping
/// stale creations cleanly whenever navigation changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PendingFirstSend<A> {
    pub selection_generation: u64,
    pub action: FirstSendAction,
    pub attachments: Vec<A>,
    pub requested_mode: AgentPermissionMode,
}

#[derive(Debug, Default)]
pub(super) struct FirstSendCoordinator<A> {
    pending: Option<PendingFirstSend<A>>,
}

impl<A> FirstSendCoordinator<A> {
    pub(super) fn start(&mut self, pending: PendingFirstSend<A>) {
        self.pending = Some(pending);
    }

    pub(super) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn peek(&self) -> Option<&PendingFirstSend<A>> {
        self.pending.as_ref()
    }

    pub(super) fn take_if_current(&mut self, generation: u64) -> Option<PendingFirstSend<A>> {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.selection_generation == generation)
        {
            self.pending.take()
        } else {
            None
        }
    }

    pub(super) fn abandon(&mut self) -> Option<PendingFirstSend<A>> {
        self.pending.take()
    }
}

/// Operation-scoped voice dictation session owned by the composer so switching
/// tasks mid-recording or mid-transcription routes transcript back to the
/// originating task's draft instead of polluting the newly selected task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DictationSession {
    pub op_id: u64,
    pub origin_session: Option<String>,
    pub origin_queue_edit: Option<String>,
}

/// Unified decoded result of a send attempt across direct replies,
/// `recover_send`, and deferred `resolve_send` receipt queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DecodedSendOutcome {
    Admitted {
        run_id: String,
        disposition: SendDisposition,
        queue_id: Option<String>,
    },
    Rejected {
        reason: SendRejectionReason,
        current: TaskSettingsSnapshot,
    },
    DefiniteFailure {
        message: Option<String>,
        interrupted: bool,
    },
    StillPending,
}

/// Decode a direct `AgentSendDecision` reply.
pub(super) fn decode_send_decision(decision: AgentSendDecision) -> DecodedSendOutcome {
    match decision {
        AgentSendDecision::Admitted {
            run_id,
            disposition,
            queue_id,
        } => DecodedSendOutcome::Admitted {
            run_id,
            disposition,
            queue_id,
        },
        AgentSendDecision::Rejected { reason, current } => {
            DecodedSendOutcome::Rejected { reason, current }
        }
    }
}

/// Decode a host receipt [`Outcome`] through the exact same
/// [`AgentSendDecision`] decoder used for direct send replies.
///
/// Critically, `Outcome::Finished(Ok(value))` may carry either an `Admitted`
/// decision (including legacy bare run-ID strings) OR a typed `Rejected`
/// decision! Treating `Ok(Rejected)` as `DecodedSendOutcome::Rejected` guarantees
/// the user's draft, attachments, and queue edit are never silently lost.
pub(super) fn decode_receipt_outcome(outcome: Option<Outcome>) -> DecodedSendOutcome {
    match outcome {
        Some(Outcome::Finished(Ok(value))) => {
            match serde_json::from_value::<AgentSendDecision>(value) {
                Ok(decision) => decode_send_decision(decision),
                Err(error) => DecodedSendOutcome::DefiniteFailure {
                    message: Some(format!("Could not decode host send decision: {error}")),
                    interrupted: false,
                },
            }
        }
        Some(Outcome::Finished(Err(message))) => DecodedSendOutcome::DefiniteFailure {
            message: Some(message),
            interrupted: false,
        },
        Some(Outcome::Missing) => DecodedSendOutcome::DefiniteFailure {
            message: None,
            interrupted: false,
        },
        Some(Outcome::Interrupted) => DecodedSendOutcome::DefiniteFailure {
            message: None,
            interrupted: true,
        },
        Some(Outcome::Pending) | None => DecodedSendOutcome::StillPending,
    }
}

/// How the UI should handle a rejected or failed send's retained draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DraftRestorationPlan {
    /// Selected task matches `origin_session` and the composer + draft
    /// attachments are empty: restore text, attachments, and queue edit now.
    RestoreIntoComposer,
    /// User moved to another task or typed new text: keep the failed/rejected
    /// send retained without clobbering their current work.
    KeepRetained,
    /// Send did not originate from the composer (e.g., steering an existing
    /// queued chip without editing it): drop retention cleanly.
    DiscardNotFromComposer,
}

pub(super) fn plan_draft_restoration(
    from_composer: bool,
    selected_session: Option<&str>,
    origin_session: &str,
    composer_is_empty: bool,
    draft_attachments_empty: bool,
) -> DraftRestorationPlan {
    if !from_composer {
        return DraftRestorationPlan::DiscardNotFromComposer;
    }
    if selected_session == Some(origin_session) && composer_is_empty && draft_attachments_empty {
        DraftRestorationPlan::RestoreIntoComposer
    } else {
        DraftRestorationPlan::KeepRetained
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maple_agent::agent::TaskSettingsValues;
    use serde_json::json;

    fn snapshot(inc: &str, rev: u64, mode: AgentPermissionMode) -> TaskSettingsSnapshot {
        TaskSettingsSnapshot {
            incarnation: inc.to_owned(),
            revision: rev,
            settings: TaskSettingsValues {
                permission_mode: mode,
            },
        }
    }

    #[test]
    fn decode_receipt_handles_legacy_string_tagged_admitted_and_rejected_identically() {
        // Legacy bare run-id string.
        assert_eq!(
            decode_receipt_outcome(Some(Outcome::Finished(Ok(json!("run-legacy"))))),
            DecodedSendOutcome::Admitted {
                run_id: "run-legacy".to_owned(),
                disposition: SendDisposition::Started,
                queue_id: None,
            }
        );

        // Tagged Admitted with UpdatedQueued.
        let admitted = serde_json::to_value(AgentSendDecision::Admitted {
            run_id: "run-2".to_owned(),
            disposition: SendDisposition::UpdatedQueued,
            queue_id: Some("q-9".to_owned()),
        })
        .unwrap();
        assert_eq!(
            decode_receipt_outcome(Some(Outcome::Finished(Ok(admitted)))),
            DecodedSendOutcome::Admitted {
                run_id: "run-2".to_owned(),
                disposition: SendDisposition::UpdatedQueued,
                queue_id: Some("q-9".to_owned()),
            }
        );

        // Tagged Rejected inside Outcome::Finished(Ok(_)) MUST decode as Rejected,
        // NEVER as "host received your message"!
        let current = snapshot("inc-1", 7, AgentPermissionMode::ReadOnly);
        let rejected = serde_json::to_value(AgentSendDecision::Rejected {
            reason: SendRejectionReason::SettingsMismatch,
            current: current.clone(),
        })
        .unwrap();
        assert_eq!(
            decode_receipt_outcome(Some(Outcome::Finished(Ok(rejected)))),
            DecodedSendOutcome::Rejected {
                reason: SendRejectionReason::SettingsMismatch,
                current,
            }
        );

        // Missing (sealed by resolve_send), Interrupted, Pending, None.
        assert_eq!(
            decode_receipt_outcome(Some(Outcome::Missing)),
            DecodedSendOutcome::DefiniteFailure {
                message: None,
                interrupted: false,
            }
        );
        assert_eq!(
            decode_receipt_outcome(Some(Outcome::Interrupted)),
            DecodedSendOutcome::DefiniteFailure {
                message: None,
                interrupted: true,
            }
        );
        assert_eq!(
            decode_receipt_outcome(Some(Outcome::Pending)),
            DecodedSendOutcome::StillPending
        );
        assert_eq!(
            decode_receipt_outcome(None),
            DecodedSendOutcome::StillPending
        );
    }

    #[test]
    fn skill_intent_preserves_origin_task_model_attachments_and_precondition_across_task_switch() {
        let precondition = SettingsPrecondition {
            incarnation: "inc-1".to_owned(),
            revision: 3,
            permission_mode: AgentPermissionMode::Auto,
        };
        let skill = SkillIntent {
            origin_session: "task-a".to_owned(),
            invocation: "/review src/lib.rs".to_owned(),
            attachments: vec!["file-a.png".to_owned()],
            model: Some("claude-sonnet".to_owned()),
            vision_capable: true,
            context_limit: Some(200_000),
            expected_settings: Some(precondition.clone()),
        };

        // Even after switching to task-b, converting the SkillIntent keeps
        // task-a's exact captured state.
        let intent = skill.into_action_intent(
            "send-1".to_owned(),
            "Expanded skill prompt".to_owned(),
            false,
            false,
            None,
        );
        let request = intent.to_send_request(vec!["uploaded-a".to_owned()]);
        assert_eq!(request.session_id, "task-a");
        assert_eq!(request.model.as_deref(), Some("claude-sonnet"));
        assert!(request.vision_capable);
        assert_eq!(request.attachments, vec!["uploaded-a".to_owned()]);
        assert_eq!(request.expected_settings, Some(precondition));
        assert_eq!(request.action, Some(MessageAction::Send));
    }

    #[test]
    fn edit_queued_intent_sets_explicit_action_and_keeps_steer_false() {
        let intent = ActionIntent::<String> {
            send_id: "send-q1".to_owned(),
            origin_session: "task-1".to_owned(),
            text: "updated queued message".to_owned(),
            attachments: Vec::new(),
            model: Some("gpt-5".to_owned()),
            vision_capable: false,
            context_limit: None,
            action: MessageAction::EditQueued {
                queue_id: "q-1".to_owned(),
            },
            expected_settings: None,
            from_composer: true,
            queue_edit_restore: Some(QueueEditRestore {
                queue_id: "q-1".to_owned(),
                stashed_draft: "previous draft".to_owned(),
            }),
        };
        let req = intent.to_send_request(Vec::new());
        assert_eq!(req.text, "updated queued message");
        assert!(!req.steer);
        assert_eq!(req.queue_id.as_deref(), Some("q-1"));
        assert_eq!(
            req.action,
            Some(MessageAction::EditQueued {
                queue_id: "q-1".to_owned(),
            })
        );
    }

    #[test]
    fn draft_restoration_never_clobbers_other_task_or_newer_typed_text() {
        assert_eq!(
            plan_draft_restoration(true, Some("task-a"), "task-a", true, true),
            DraftRestorationPlan::RestoreIntoComposer
        );
        assert_eq!(
            plan_draft_restoration(true, Some("task-b"), "task-a", true, true),
            DraftRestorationPlan::KeepRetained
        );
        assert_eq!(
            plan_draft_restoration(true, Some("task-a"), "task-a", false, true),
            DraftRestorationPlan::KeepRetained
        );
        assert_eq!(
            plan_draft_restoration(false, Some("task-a"), "task-a", true, true),
            DraftRestorationPlan::DiscardNotFromComposer
        );
    }

    #[test]
    fn first_send_coordinator_drops_on_stale_generation() {
        let mut coord = FirstSendCoordinator::<String>::default();
        coord.start(PendingFirstSend {
            selection_generation: 4,
            action: FirstSendAction::Message {
                text: "hello".to_owned(),
                steer: false,
            },
            attachments: vec!["a.txt".to_owned()],
            requested_mode: AgentPermissionMode::ReadOnly,
        });
        assert!(coord.take_if_current(5).is_none());
        assert!(coord.is_pending());
        let taken = coord.take_if_current(4).expect("matching generation");
        assert_eq!(taken.action.text(), "hello");
        assert!(!coord.is_pending());
    }
}
