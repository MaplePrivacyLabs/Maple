//! Pure client state machine for versioned configuration resources.
//!
//! Zero GPUI dependency. Every mutable configuration resource follows one
//! uniform protocol:
//! - Authoritative host truth is `(incarnation, revision, values)`.
//! - Every user edit uses Strict CAS (`update_task_settings`) matching
//!   `(expected_incarnation, base_revision)`. There are no special-case
//!   downgrade bypasses.
//! - Conflicts install authoritative host truth immediately, clear queued
//!   follow-ups, emit a clear notice, and keep controls immediately clickable.
//! - Uncertain writes (timeouts or disconnects) transition into conditional
//!   revision retirement (`resolve_task_settings_change`), never replaying a
//!   stale write blindly.
//!
//! Today this manages task settings (`permission_mode` first); `ResourceKey`,
//! `TaskSettingsPatch`, and `TaskSettingsValues` are structured so `model`,
//! `thinking_level`, `session_mcp`, project defaults, and account defaults
//! ride the exact same reducer in follow-up changes.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use maple_agent::agent::{
    AgentPermissionMode, AgentResolveTaskSettingsRequest, AgentResolveTaskSettingsResult,
    AgentSessionSummary, AgentUpdateTaskSettingsRequest, SettingsPrecondition, TaskSettingsPatch,
    TaskSettingsRejectionReason, TaskSettingsSnapshot, TaskSettingsValues,
};

/// Delay before a pending settings change shows an inline spinner so fast
/// local round-trips never flicker.
pub(super) const PENDING_SPINNER_DELAY: Duration = Duration::from_millis(250);

/// Extensible resource identifier for uniform settings synchronization.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum ResourceKey {
    Task(String),
}

/// An optimistic-concurrency update currently in flight to the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PendingWrite {
    pub operation_id: String,
    pub expected_incarnation: String,
    pub base_revision: u64,
    pub patch: TaskSettingsPatch,
    pub started_at: Instant,
}

/// A settings write whose outcome is unknown because its reply timed out or
/// the connection dropped. It must be resolved via host conditional revision
/// retirement before another write or guarded send proceeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UncertainWrite {
    pub operation_id: String,
    pub expected_incarnation: String,
    pub lost_base_revision: u64,
    pub lost_patch: TaskSettingsPatch,
    pub started_at: Instant,
    pub resolve_in_flight: bool,
}

/// Lifecycle phase of a single task's settings synchronization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SyncPhase {
    Idle,
    Saving(PendingWrite),
    Resolving(UncertainWrite),
    WaitingForConnection(UncertainWrite),
}

/// Single per-task record replacing all ad-hoc mode synchronization maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TaskSettingsEntry {
    /// Latest host-confirmed versioned snapshot `(incarnation, revision, values)`.
    /// Never contains a guessed or locally fabricated revision.
    pub confirmed: Option<TaskSettingsSnapshot>,
    /// Last mode observed from a summary before incarnation bootstrap or on an
    /// unsupported older remote host (display-only; never used as a CAS token).
    pub observed_mode: Option<AgentPermissionMode>,
    pub phase: SyncPhase,
    /// Latest user intent picked while a write or retirement was in flight.
    pub next: Option<TaskSettingsPatch>,
    pub spinner_since: Option<Instant>,
}

impl Default for TaskSettingsEntry {
    fn default() -> Self {
        Self {
            confirmed: None,
            observed_mode: None,
            phase: SyncPhase::Idle,
            next: None,
            spinner_since: None,
        }
    }
}

/// Single derived view driving both the composer permission strip/menu and
/// composer/queue send gating.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PermissionChipView {
    /// Mode displayed in the chip/picker (user's pending pick if saving or
    /// resolving, otherwise the authoritative host mode).
    pub displayed_mode: AgentPermissionMode,
    /// Authoritative host mode currently in force.
    pub confirmed_mode: AgentPermissionMode,
    /// True while a write or conditional retirement is in flight.
    pub is_pending: bool,
    /// When a newer pick is queued behind an earlier in-flight write, names
    /// the intermediate mode that may briefly apply before the final pick.
    pub intermediate_mode: Option<AgentPermissionMode>,
    /// True once the pending operation has lasted at least
    /// [`PENDING_SPINNER_DELAY`].
    pub spinner_due: bool,
    /// True when connected to a paired remote host that does not advertise
    /// `task_settings_v1`.
    pub read_only_unsupported: bool,
}

/// Result of querying whether a task's settings state allows a guarded send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SendSettingsGate {
    /// Host truth is settled and carries a concrete `(incarnation, revision, mode)`.
    Ready(SettingsPrecondition),
    /// A permission change or retirement is still in flight; send must wait.
    PendingChange,
    /// No versioned snapshot has been observed yet (for example before
    /// bootstrap finishes or on an unbootstrapped test fixture).
    UnconfirmedSnapshot,
    /// Connected to a remote host without `task_settings_v1`.
    UnsupportedRemoteHost,
}

/// Side effects emitted by [`SettingsStore`] transitions for the shell to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SettingsEffect {
    SendUpdate(AgentUpdateTaskSettingsRequest),
    SendResolve(AgentResolveTaskSettingsRequest),
    ShowConflictNotice {
        task_id: String,
        authoritative: AgentPermissionMode,
        reason: TaskSettingsRejectionReason,
    },
    ShowChangeNotSavedNotice {
        task_id: String,
        authoritative: AgentPermissionMode,
    },
    ShowSaveError {
        task_id: String,
    },
    ShowDisconnectedNotice,
    ShowUnsupportedRemoteHostNotice,
    NeedSnapshot {
        task_id: String,
    },
}

/// Client-side store of per-task settings state machines.
#[derive(Debug, Default)]
pub(super) struct SettingsStore {
    current_incarnation: Option<String>,
    entries: HashMap<ResourceKey, TaskSettingsEntry>,
    next_op_seq: u64,
}

impl SettingsStore {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn current_incarnation(&self) -> Option<&str> {
        self.current_incarnation.as_deref()
    }

    fn alloc_operation_id(&mut self, prefix: &str) -> String {
        self.next_op_seq = self.next_op_seq.wrapping_add(1);
        format!("{prefix}-{}", self.next_op_seq)
    }

    /// Observe the authoritative store incarnation reported by
    /// `NavigationBootstrap` or `PagedTaskDetail`. If the incarnation rotated
    /// (for example after store replacement), any pending writes tied to the
    /// retired incarnation are cleared cleanly so stale operations are never
    /// replayed across incarnations.
    pub(super) fn observe_incarnation(&mut self, incarnation: &str) -> Vec<SettingsEffect> {
        if incarnation.is_empty() {
            return Vec::new();
        }
        let rotated = self
            .current_incarnation
            .as_deref()
            .is_some_and(|existing| existing != incarnation);
        self.current_incarnation = Some(incarnation.to_owned());
        if !rotated {
            return Vec::new();
        }
        let mut effects = Vec::new();
        for (key, entry) in &mut self.entries {
            let ResourceKey::Task(task_id) = key;
            let stale_confirmed = entry
                .confirmed
                .as_ref()
                .is_some_and(|snap| snap.incarnation != incarnation);
            if stale_confirmed {
                entry.confirmed = None;
            }
            let stale_phase = match &entry.phase {
                SyncPhase::Idle => false,
                SyncPhase::Saving(write) => write.expected_incarnation != incarnation,
                SyncPhase::Resolving(write) | SyncPhase::WaitingForConnection(write) => {
                    write.expected_incarnation != incarnation
                }
            };
            if stale_phase {
                entry.phase = SyncPhase::Idle;
                entry.next = None;
                entry.spinner_since = None;
                if let Some(mode) = entry.observed_mode {
                    effects.push(SettingsEffect::ShowConflictNotice {
                        task_id: task_id.clone(),
                        authoritative: mode,
                        reason: TaskSettingsRejectionReason::IncarnationMismatch,
                    });
                }
            }
        }
        effects
    }

    /// Observe an `AgentSessionSummary` from a session list, open-task reply,
    /// `SessionCreated`, or `SessionUpdated` event. When the host store
    /// incarnation is known, promotes the summary into a versioned
    /// [`TaskSettingsSnapshot`].
    pub(super) fn observe_session_summary(
        &mut self,
        session: &AgentSessionSummary,
    ) -> Vec<SettingsEffect> {
        if let (Some(incarnation), Some(revision)) =
            (self.current_incarnation.clone(), session.config_revision)
        {
            let snapshot = TaskSettingsSnapshot {
                incarnation,
                revision,
                settings: TaskSettingsValues {
                    permission_mode: session.permission_mode,
                },
            };
            return self.observe_snapshot(&session.id, snapshot);
        }
        let entry = self
            .entries
            .entry(ResourceKey::Task(session.id.clone()))
            .or_default();
        entry.observed_mode = Some(session.permission_mode);
        Vec::new()
    }

    /// Observe a snapshot carried by a historical send receipt (`Rejected`).
    /// Never rotates `current_incarnation` backwards to a retired host
    /// incarnation: if the receipt belongs to an older incarnation, requests a
    /// live snapshot refresh instead of clobbering other tasks' confirmed state.
    pub(super) fn observe_receipt_snapshot(
        &mut self,
        task_id: &str,
        snapshot: TaskSettingsSnapshot,
    ) -> Vec<SettingsEffect> {
        if self
            .current_incarnation
            .as_deref()
            .is_some_and(|current| current != snapshot.incarnation)
        {
            return vec![SettingsEffect::NeedSnapshot {
                task_id: task_id.to_owned(),
            }];
        }
        self.observe_snapshot(task_id, snapshot)
    }

    /// Register an uncertain settings write initiated outside the normal
    /// `pick_permission_mode` path (for example new-task initial setup timing
    /// out mid-flight) so conditional revision retirement always runs and
    /// prevents a delayed write from committing unretired.
    pub(super) fn register_uncertain_write(
        &mut self,
        task_id: &str,
        base: TaskSettingsSnapshot,
        lost_mode: AgentPermissionMode,
        now: Instant,
        connected: bool,
    ) -> Vec<SettingsEffect> {
        let mut effects = self.observe_incarnation(&base.incarnation);
        let operation_id = self.alloc_operation_id("settings-res");
        let entry = self
            .entries
            .entry(ResourceKey::Task(task_id.to_owned()))
            .or_default();
        if entry.confirmed.is_none() {
            entry.observed_mode = Some(base.settings.permission_mode);
            entry.confirmed = Some(base.clone());
        }
        let uncertain = UncertainWrite {
            operation_id: operation_id.clone(),
            expected_incarnation: base.incarnation.clone(),
            lost_base_revision: base.revision,
            lost_patch: TaskSettingsPatch::permission_mode(lost_mode),
            started_at: now,
            resolve_in_flight: connected,
        };
        if entry.spinner_since.is_none() {
            entry.spinner_since = Some(now);
        }
        if connected {
            entry.phase = SyncPhase::Resolving(uncertain);
            effects.push(SettingsEffect::SendResolve(
                AgentResolveTaskSettingsRequest {
                    session_id: task_id.to_owned(),
                    expected_incarnation: base.incarnation,
                    lost_base_revision: base.revision,
                    operation_id: Some(operation_id),
                },
            ));
        } else {
            entry.phase = SyncPhase::WaitingForConnection(uncertain);
        }
        effects
    }

    /// Observe an authoritative host [`TaskSettingsSnapshot`].
    ///
    /// - Ignores stale snapshots from the same incarnation with a lower revision.
    /// - Updates `confirmed` on newer revisions or rotated incarnations.
    /// - Keeps `Saving` open for its own RPC reply on the same incarnation so
    ///   an out-of-order `SessionUpdated` arriving just before the RPC reply
    ///   neither hides a conflict nor drops queued `next`.
    /// - Settles `Resolving` / `WaitingForConnection` immediately if the host
    ///   revision has already moved past `lost_base_revision` (proving the
    ///   lost write's CAS precondition is permanently dead).
    pub(super) fn observe_snapshot(
        &mut self,
        task_id: &str,
        snapshot: TaskSettingsSnapshot,
    ) -> Vec<SettingsEffect> {
        let mut effects = self.observe_incarnation(&snapshot.incarnation);
        let entry = self
            .entries
            .entry(ResourceKey::Task(task_id.to_owned()))
            .or_default();

        if let Some(confirmed) = &entry.confirmed
            && confirmed.incarnation == snapshot.incarnation
            && snapshot.revision < confirmed.revision
        {
            return effects;
        }

        let authoritative_mode = snapshot.settings.permission_mode;
        entry.observed_mode = Some(authoritative_mode);
        entry.confirmed = Some(snapshot.clone());

        match &entry.phase {
            SyncPhase::Idle => {}
            SyncPhase::Saving(pending) => {
                if pending.expected_incarnation != snapshot.incarnation {
                    entry.phase = SyncPhase::Idle;
                    entry.next = None;
                    entry.spinner_since = None;
                    effects.push(SettingsEffect::ShowConflictNotice {
                        task_id: task_id.to_owned(),
                        authoritative: authoritative_mode,
                        reason: TaskSettingsRejectionReason::IncarnationMismatch,
                    });
                }
            }
            SyncPhase::Resolving(uncertain) => {
                if uncertain.expected_incarnation != snapshot.incarnation {
                    entry.phase = SyncPhase::Idle;
                    entry.next = None;
                    entry.spinner_since = None;
                    effects.push(SettingsEffect::ShowConflictNotice {
                        task_id: task_id.to_owned(),
                        authoritative: authoritative_mode,
                        reason: TaskSettingsRejectionReason::IncarnationMismatch,
                    });
                } else if snapshot.revision > uncertain.lost_base_revision.saturating_add(1) {
                    // A third party advanced the task strictly past the single
                    // revision our in-flight retirement would produce: settle
                    // cleanly and surface a conflict instead of overwriting it.
                    let lost_mode = uncertain.lost_patch.permission_mode;
                    let queued_differs = entry
                        .next
                        .as_ref()
                        .and_then(|patch| patch.permission_mode)
                        .is_some_and(|desired| desired != authoritative_mode);
                    entry.phase = SyncPhase::Idle;
                    entry.next = None;
                    entry.spinner_since = None;
                    if queued_differs || lost_mode != Some(authoritative_mode) {
                        effects.push(SettingsEffect::ShowConflictNotice {
                            task_id: task_id.to_owned(),
                            authoritative: authoritative_mode,
                            reason: TaskSettingsRejectionReason::RevisionConflict,
                        });
                    }
                }
                // If `snapshot.revision == lost_base_revision + 1`, this
                // `SessionUpdated` may be our own retirement's broadcast
                // arriving before `on_resolve_result`: keep `Resolving` open
                // (like `Saving`) so `on_resolve_result` decides without
                // dropping a coalesced user pick.
            }
            SyncPhase::WaitingForConnection(uncertain) => {
                if uncertain.expected_incarnation != snapshot.incarnation {
                    entry.phase = SyncPhase::Idle;
                    entry.next = None;
                    entry.spinner_since = None;
                    effects.push(SettingsEffect::ShowConflictNotice {
                        task_id: task_id.to_owned(),
                        authoritative: authoritative_mode,
                        reason: TaskSettingsRejectionReason::IncarnationMismatch,
                    });
                } else if snapshot.revision > uncertain.lost_base_revision {
                    // No resolve RPC is in flight yet and the lost write's base
                    // revision is already dead under Strict CAS. Settle cleanly
                    // to host truth; drop any queued follow-up that differs.
                    let lost_mode = uncertain.lost_patch.permission_mode;
                    let queued_differs = entry
                        .next
                        .as_ref()
                        .and_then(|patch| patch.permission_mode)
                        .is_some_and(|desired| desired != authoritative_mode);
                    entry.phase = SyncPhase::Idle;
                    entry.next = None;
                    entry.spinner_since = None;
                    if queued_differs || lost_mode != Some(authoritative_mode) {
                        effects.push(SettingsEffect::ShowConflictNotice {
                            task_id: task_id.to_owned(),
                            authoritative: authoritative_mode,
                            reason: TaskSettingsRejectionReason::RevisionConflict,
                        });
                    }
                }
            }
        }
        effects
    }

    /// User selected `mode` for `task_id`.
    ///
    /// Uniform Strict CAS:
    /// - If idle and matching confirmed mode: no-op.
    /// - If idle and connected: issues `update_task_settings` with exact
    ///   `(incarnation, base_revision)`.
    /// - If a write or retirement is already in flight: coalesces the latest
    ///   pick into `next` (including bouncing back to the original mode while
    ///   the first write is still in flight).
    pub(super) fn pick_permission_mode(
        &mut self,
        task_id: &str,
        mode: AgentPermissionMode,
        now: Instant,
        connected: bool,
        supports_task_settings: bool,
    ) -> Vec<SettingsEffect> {
        if !supports_task_settings {
            return vec![SettingsEffect::ShowUnsupportedRemoteHostNotice];
        }
        let key = ResourceKey::Task(task_id.to_owned());
        let Some(entry) = self.entries.get_mut(&key) else {
            return vec![SettingsEffect::NeedSnapshot {
                task_id: task_id.to_owned(),
            }];
        };

        match &entry.phase {
            SyncPhase::Idle => {
                let Some(confirmed) = entry.confirmed.clone() else {
                    return vec![SettingsEffect::NeedSnapshot {
                        task_id: task_id.to_owned(),
                    }];
                };
                if confirmed.settings.permission_mode == mode {
                    return Vec::new();
                }
                if !connected {
                    return vec![SettingsEffect::ShowDisconnectedNotice];
                }
                let operation_id = self.alloc_operation_id("settings-upd");
                let patch = TaskSettingsPatch::permission_mode(mode);
                let request = AgentUpdateTaskSettingsRequest {
                    session_id: task_id.to_owned(),
                    expected_incarnation: confirmed.incarnation.clone(),
                    base_revision: confirmed.revision,
                    operation_id: Some(operation_id.clone()),
                    patch: patch.clone(),
                };
                let entry = self.entries.get_mut(&key).expect("entry exists");
                entry.phase = SyncPhase::Saving(PendingWrite {
                    operation_id,
                    expected_incarnation: confirmed.incarnation,
                    base_revision: confirmed.revision,
                    patch,
                    started_at: now,
                });
                entry.next = None;
                entry.spinner_since = Some(now);
                vec![SettingsEffect::SendUpdate(request)]
            }
            SyncPhase::Saving(pending) => {
                if pending.patch.permission_mode == Some(mode) {
                    entry.next = None;
                } else {
                    entry.next = Some(TaskSettingsPatch::permission_mode(mode));
                }
                Vec::new()
            }
            SyncPhase::Resolving(_) | SyncPhase::WaitingForConnection(_) => {
                entry.next = Some(TaskSettingsPatch::permission_mode(mode));
                Vec::new()
            }
        }
    }

    /// Handle `AgentUpdateTaskSettingsResult::Applied`.
    pub(super) fn on_update_applied(
        &mut self,
        task_id: &str,
        operation_id: &str,
        snapshot: TaskSettingsSnapshot,
        now: Instant,
        connected: bool,
    ) -> Vec<SettingsEffect> {
        let mut effects = self.observe_incarnation(&snapshot.incarnation);
        let key = ResourceKey::Task(task_id.to_owned());
        let entry = self.entries.entry(key.clone()).or_default();

        let should_install = entry.confirmed.as_ref().is_none_or(|existing| {
            existing.incarnation != snapshot.incarnation || snapshot.revision >= existing.revision
        });
        if should_install {
            entry.observed_mode = Some(snapshot.settings.permission_mode);
            entry.confirmed = Some(snapshot.clone());
        }

        let matches_pending = matches!(
            &entry.phase,
            SyncPhase::Saving(pending) if pending.operation_id == operation_id
        );
        if !matches_pending {
            return effects;
        }

        let next_patch = entry.next.take();
        let confirmed = entry.confirmed.clone().unwrap_or_else(|| snapshot.clone());
        let superseded =
            confirmed.incarnation != snapshot.incarnation || confirmed.revision > snapshot.revision;
        if let Some(patch) = next_patch {
            if superseded {
                // Another computer changed this task after our in-flight write
                // committed and before our coalesced pick was dispatched. Never
                // rebase a coalesced pick onto a revision the user never saw.
                entry.phase = SyncPhase::Idle;
                entry.spinner_since = None;
                if patch.permission_mode != Some(confirmed.settings.permission_mode) {
                    effects.push(SettingsEffect::ShowConflictNotice {
                        task_id: task_id.to_owned(),
                        authoritative: confirmed.settings.permission_mode,
                        reason: if confirmed.incarnation != snapshot.incarnation {
                            TaskSettingsRejectionReason::IncarnationMismatch
                        } else {
                            TaskSettingsRejectionReason::RevisionConflict
                        },
                    });
                }
            } else if patch.permission_mode != Some(snapshot.settings.permission_mode) {
                if connected {
                    let next_op = self.alloc_operation_id("settings-upd");
                    let request = AgentUpdateTaskSettingsRequest {
                        session_id: task_id.to_owned(),
                        expected_incarnation: snapshot.incarnation.clone(),
                        base_revision: snapshot.revision,
                        operation_id: Some(next_op.clone()),
                        patch: patch.clone(),
                    };
                    let entry = self.entries.get_mut(&key).expect("entry exists");
                    entry.phase = SyncPhase::Saving(PendingWrite {
                        operation_id: next_op,
                        expected_incarnation: snapshot.incarnation,
                        base_revision: snapshot.revision,
                        patch,
                        started_at: now,
                    });
                    if entry.spinner_since.is_none() {
                        entry.spinner_since = Some(now);
                    }
                    effects.push(SettingsEffect::SendUpdate(request));
                } else {
                    entry.phase = SyncPhase::Idle;
                    entry.spinner_since = None;
                    effects.push(SettingsEffect::ShowDisconnectedNotice);
                }
            } else {
                entry.phase = SyncPhase::Idle;
                entry.spinner_since = None;
            }
        } else {
            entry.phase = SyncPhase::Idle;
            entry.spinner_since = None;
        }
        effects
    }

    /// Handle `AgentUpdateTaskSettingsResult::Conflict`.
    /// Installs authoritative host truth immediately, clears queued intent,
    /// emits a conflict notice, and leaves controls immediately clickable.
    pub(super) fn on_update_conflict(
        &mut self,
        task_id: &str,
        operation_id: &str,
        reason: TaskSettingsRejectionReason,
        current: TaskSettingsSnapshot,
    ) -> Vec<SettingsEffect> {
        let mut effects = self.observe_incarnation(&current.incarnation);
        let entry = self
            .entries
            .entry(ResourceKey::Task(task_id.to_owned()))
            .or_default();

        let should_install = entry.confirmed.as_ref().is_none_or(|existing| {
            existing.incarnation != current.incarnation || current.revision >= existing.revision
        });
        if should_install {
            entry.observed_mode = Some(current.settings.permission_mode);
            entry.confirmed = Some(current.clone());
        }

        let matches_pending = matches!(
            &entry.phase,
            SyncPhase::Saving(pending) if pending.operation_id == operation_id
        );
        if matches_pending {
            let authoritative = entry
                .confirmed
                .as_ref()
                .map_or(current.settings.permission_mode, |snap| {
                    snap.settings.permission_mode
                });
            entry.phase = SyncPhase::Idle;
            entry.next = None;
            entry.spinner_since = None;
            effects.push(SettingsEffect::ShowConflictNotice {
                task_id: task_id.to_owned(),
                authoritative,
                reason,
            });
        }
        effects
    }

    /// Handle a definite host refusal (not a timeout or transport drop),
    /// returning to confirmed host truth cleanly.
    pub(super) fn on_update_failed_definite(
        &mut self,
        task_id: &str,
        operation_id: &str,
    ) -> Vec<SettingsEffect> {
        let Some(entry) = self.entries.get_mut(&ResourceKey::Task(task_id.to_owned())) else {
            return Vec::new();
        };
        let matches_pending = matches!(
            &entry.phase,
            SyncPhase::Saving(pending) if pending.operation_id == operation_id
        );
        if !matches_pending {
            return Vec::new();
        }
        entry.phase = SyncPhase::Idle;
        entry.next = None;
        entry.spinner_since = None;
        vec![SettingsEffect::ShowSaveError {
            task_id: task_id.to_owned(),
        }]
    }

    /// Handle an uncertain update outcome (per-call timeout or transport drop).
    /// Transitions into conditional revision retirement (`resolve_task_settings_change`)
    /// immediately if connected, or waits for reconnect otherwise.
    pub(super) fn on_update_uncertain(
        &mut self,
        task_id: &str,
        operation_id: &str,
        connected: bool,
    ) -> Vec<SettingsEffect> {
        let key = ResourceKey::Task(task_id.to_owned());
        let pending = match self.entries.get(&key).map(|entry| &entry.phase) {
            Some(SyncPhase::Saving(pending)) if pending.operation_id == operation_id => {
                pending.clone()
            }
            _ => return Vec::new(),
        };
        let resolve_op = self.alloc_operation_id("settings-res");
        let uncertain = UncertainWrite {
            operation_id: resolve_op.clone(),
            expected_incarnation: pending.expected_incarnation.clone(),
            lost_base_revision: pending.base_revision,
            lost_patch: pending.patch,
            started_at: pending.started_at,
            resolve_in_flight: connected,
        };
        let entry = self.entries.get_mut(&key).expect("entry exists");
        if connected {
            let request = AgentResolveTaskSettingsRequest {
                session_id: task_id.to_owned(),
                expected_incarnation: uncertain.expected_incarnation.clone(),
                lost_base_revision: uncertain.lost_base_revision,
                operation_id: Some(resolve_op),
            };
            entry.phase = SyncPhase::Resolving(uncertain);
            vec![SettingsEffect::SendResolve(request)]
        } else {
            entry.phase = SyncPhase::WaitingForConnection(uncertain);
            Vec::new()
        }
    }

    /// Handle `AgentResolveTaskSettingsResult`.
    pub(super) fn on_resolve_result(
        &mut self,
        task_id: &str,
        operation_id: &str,
        result: AgentResolveTaskSettingsResult,
        now: Instant,
        connected: bool,
    ) -> Vec<SettingsEffect> {
        let mut effects = self.observe_incarnation(&result.snapshot.incarnation);
        let key = ResourceKey::Task(task_id.to_owned());
        let entry = self.entries.entry(key.clone()).or_default();

        let should_install = entry.confirmed.as_ref().is_none_or(|existing| {
            existing.incarnation != result.snapshot.incarnation
                || result.snapshot.revision >= existing.revision
        });
        if should_install {
            entry.observed_mode = Some(result.snapshot.settings.permission_mode);
            entry.confirmed = Some(result.snapshot.clone());
        }

        let uncertain = match &entry.phase {
            SyncPhase::Resolving(uncertain) if uncertain.operation_id == operation_id => {
                uncertain.clone()
            }
            _ => return effects,
        };

        let next_patch = entry.next.take();
        let reply_snapshot = result.snapshot;
        let confirmed = entry
            .confirmed
            .clone()
            .unwrap_or_else(|| reply_snapshot.clone());
        let authoritative = confirmed.settings.permission_mode;
        let superseded = confirmed.incarnation != reply_snapshot.incarnation
            || confirmed.revision > reply_snapshot.revision;

        if result.retired {
            // Host proved the lost write never applied and permanently retired
            // `lost_base_revision`. Flush a queued user pick ONLY against the
            // exact retired snapshot — never rebase onto a newer remote change.
            if let Some(patch) = next_patch {
                if superseded {
                    entry.phase = SyncPhase::Idle;
                    entry.spinner_since = None;
                    if patch.permission_mode != Some(authoritative) {
                        effects.push(SettingsEffect::ShowConflictNotice {
                            task_id: task_id.to_owned(),
                            authoritative,
                            reason: if confirmed.incarnation != reply_snapshot.incarnation {
                                TaskSettingsRejectionReason::IncarnationMismatch
                            } else {
                                TaskSettingsRejectionReason::RevisionConflict
                            },
                        });
                    }
                    return effects;
                }
                if patch.permission_mode != Some(reply_snapshot.settings.permission_mode) {
                    if connected {
                        let next_op = self.alloc_operation_id("settings-upd");
                        let request = AgentUpdateTaskSettingsRequest {
                            session_id: task_id.to_owned(),
                            expected_incarnation: reply_snapshot.incarnation.clone(),
                            base_revision: reply_snapshot.revision,
                            operation_id: Some(next_op.clone()),
                            patch: patch.clone(),
                        };
                        let entry = self.entries.get_mut(&key).expect("entry exists");
                        entry.phase = SyncPhase::Saving(PendingWrite {
                            operation_id: next_op,
                            expected_incarnation: reply_snapshot.incarnation,
                            base_revision: reply_snapshot.revision,
                            patch,
                            started_at: now,
                        });
                        if entry.spinner_since.is_none() {
                            entry.spinner_since = Some(now);
                        }
                        effects.push(SettingsEffect::SendUpdate(request));
                        return effects;
                    }
                    entry.phase = SyncPhase::Idle;
                    entry.spinner_since = None;
                    effects.push(SettingsEffect::ShowDisconnectedNotice);
                    return effects;
                }
            }
            entry.phase = SyncPhase::Idle;
            entry.spinner_since = None;
            effects.push(SettingsEffect::ShowChangeNotSavedNotice {
                task_id: task_id.to_owned(),
                authoritative,
            });
            return effects;
        }

        // `!result.retired`: the revision already advanced (either the lost
        // write applied or another computer modified the task). Never overwrite
        // silently with a queued follow-up.
        entry.phase = SyncPhase::Idle;
        entry.spinner_since = None;
        let queued_differs = next_patch
            .and_then(|patch| patch.permission_mode)
            .is_some_and(|desired| desired != authoritative);
        if queued_differs || uncertain.lost_patch.permission_mode != Some(authoritative) {
            effects.push(SettingsEffect::ShowConflictNotice {
                task_id: task_id.to_owned(),
                authoritative,
                reason: TaskSettingsRejectionReason::RevisionConflict,
            });
        }
        effects
    }

    /// Handle a failed or timed-out `resolve_task_settings_change` RPC.
    /// Keeps the task in `WaitingForConnection` so reconnect or recovery retry
    /// ticks automatically re-run the idempotent retirement call (never wedging).
    pub(super) fn on_resolve_failed(&mut self, task_id: &str, operation_id: &str) {
        let Some(entry) = self.entries.get_mut(&ResourceKey::Task(task_id.to_owned())) else {
            return;
        };
        if let SyncPhase::Resolving(mut uncertain) = entry.phase.clone()
            && uncertain.operation_id == operation_id
        {
            uncertain.resolve_in_flight = false;
            entry.phase = SyncPhase::WaitingForConnection(uncertain);
        }
    }

    /// Connection dropped: move every in-flight `Saving` or `Resolving` entry
    /// into `WaitingForConnection` so reconnect runs conditional retirement.
    pub(super) fn on_disconnected(&mut self) {
        for entry in self.entries.values_mut() {
            match entry.phase.clone() {
                SyncPhase::Idle => {}
                SyncPhase::Saving(pending) => {
                    entry.phase = SyncPhase::WaitingForConnection(UncertainWrite {
                        operation_id: pending.operation_id,
                        expected_incarnation: pending.expected_incarnation,
                        lost_base_revision: pending.base_revision,
                        lost_patch: pending.patch,
                        started_at: pending.started_at,
                        resolve_in_flight: false,
                    });
                }
                SyncPhase::Resolving(mut uncertain) => {
                    uncertain.resolve_in_flight = false;
                    entry.phase = SyncPhase::WaitingForConnection(uncertain);
                }
                SyncPhase::WaitingForConnection(_) => {}
            }
        }
    }

    /// Issue `resolve_task_settings_change` for every task waiting for
    /// conditional retirement (called after reconnect snapshot observation and
    /// on recovery retry ticks).
    pub(super) fn flush_pending_resolutions(&mut self) -> Vec<SettingsEffect> {
        let waiting_keys: Vec<String> = self
            .entries
            .iter()
            .filter_map(|(key, entry)| match (key, &entry.phase) {
                (ResourceKey::Task(task_id), SyncPhase::WaitingForConnection(_)) => {
                    Some(task_id.clone())
                }
                _ => None,
            })
            .collect();

        let mut effects = Vec::new();
        for task_id in waiting_keys {
            let resolve_op = self.alloc_operation_id("settings-res");
            let key = ResourceKey::Task(task_id.clone());
            if let Some(entry) = self.entries.get_mut(&key)
                && let SyncPhase::WaitingForConnection(mut uncertain) = entry.phase.clone()
            {
                uncertain.operation_id = resolve_op.clone();
                uncertain.resolve_in_flight = true;
                let request = AgentResolveTaskSettingsRequest {
                    session_id: task_id,
                    expected_incarnation: uncertain.expected_incarnation.clone(),
                    lost_base_revision: uncertain.lost_base_revision,
                    operation_id: Some(resolve_op),
                };
                entry.phase = SyncPhase::Resolving(uncertain);
                effects.push(SettingsEffect::SendResolve(request));
            }
        }
        effects
    }

    /// True when any task still needs conditional retirement retried.
    pub(super) fn has_waiting_resolutions(&self) -> bool {
        self.entries
            .values()
            .any(|entry| matches!(entry.phase, SyncPhase::WaitingForConnection(_)))
    }

    /// Remove a deleted task's entry cleanly.
    pub(super) fn remove_task(&mut self, task_id: &str) {
        self.entries.remove(&ResourceKey::Task(task_id.to_owned()));
    }

    /// True while `task_id` has an unconfirmed settings write or retirement.
    pub(super) fn is_pending(&self, task_id: &str) -> bool {
        self.entries
            .get(&ResourceKey::Task(task_id.to_owned()))
            .is_some_and(|entry| !matches!(entry.phase, SyncPhase::Idle))
    }

    /// Single authoritative send precondition query used by composer, skills,
    /// uploads, and queued-message steering.
    pub(super) fn send_gate(
        &self,
        task_id: &str,
        supports_task_settings: bool,
    ) -> SendSettingsGate {
        if !supports_task_settings {
            return SendSettingsGate::UnsupportedRemoteHost;
        }
        let Some(entry) = self.entries.get(&ResourceKey::Task(task_id.to_owned())) else {
            return SendSettingsGate::UnconfirmedSnapshot;
        };
        if !matches!(entry.phase, SyncPhase::Idle) {
            return SendSettingsGate::PendingChange;
        }
        match &entry.confirmed {
            Some(snapshot) => SendSettingsGate::Ready(SettingsPrecondition {
                incarnation: snapshot.incarnation.clone(),
                revision: snapshot.revision,
                permission_mode: snapshot.settings.permission_mode,
            }),
            None => SendSettingsGate::UnconfirmedSnapshot,
        }
    }

    /// Derive the single [`PermissionChipView`] for `task_id` (or `fallback_mode`
    /// on a new-task draft screen where no task exists yet).
    pub(super) fn chip_view(
        &self,
        task_id: Option<&str>,
        fallback_mode: AgentPermissionMode,
        now: Instant,
        supports_task_settings: bool,
    ) -> PermissionChipView {
        let Some(task_id) = task_id else {
            return PermissionChipView {
                displayed_mode: fallback_mode,
                confirmed_mode: fallback_mode,
                is_pending: false,
                intermediate_mode: None,
                spinner_due: false,
                read_only_unsupported: !supports_task_settings,
            };
        };
        let Some(entry) = self.entries.get(&ResourceKey::Task(task_id.to_owned())) else {
            return PermissionChipView {
                displayed_mode: fallback_mode,
                confirmed_mode: fallback_mode,
                is_pending: false,
                intermediate_mode: None,
                spinner_due: false,
                read_only_unsupported: !supports_task_settings,
            };
        };
        let confirmed_mode = entry
            .confirmed
            .as_ref()
            .map(|snap| snap.settings.permission_mode)
            .or(entry.observed_mode)
            .unwrap_or(fallback_mode);

        let (displayed_mode, is_pending, intermediate_mode) = match &entry.phase {
            SyncPhase::Idle => (confirmed_mode, false, None),
            SyncPhase::Saving(pending) => {
                let in_flight = pending.patch.permission_mode.unwrap_or(confirmed_mode);
                match entry.next.as_ref().and_then(|next| next.permission_mode) {
                    Some(queued) => (queued, true, Some(in_flight)),
                    None => (in_flight, true, None),
                }
            }
            SyncPhase::Resolving(uncertain) | SyncPhase::WaitingForConnection(uncertain) => {
                let in_flight = uncertain
                    .lost_patch
                    .permission_mode
                    .unwrap_or(confirmed_mode);
                match entry.next.as_ref().and_then(|next| next.permission_mode) {
                    Some(queued) => (queued, true, Some(in_flight)),
                    None => (in_flight, true, None),
                }
            }
        };

        let spinner_due = is_pending
            && entry
                .spinner_since
                .is_some_and(|since| now.saturating_duration_since(since) >= PENDING_SPINNER_DELAY);

        PermissionChipView {
            displayed_mode,
            confirmed_mode,
            is_pending,
            intermediate_mode,
            spinner_due,
            read_only_unsupported: !supports_task_settings,
        }
    }

    /// Earliest instant when `task_id`'s pending spinner becomes due (for
    /// scheduling a single delayed repaint instead of polling).
    pub(super) fn spinner_due_at(&self, task_id: &str) -> Option<Instant> {
        let entry = self.entries.get(&ResourceKey::Task(task_id.to_owned()))?;
        if matches!(entry.phase, SyncPhase::Idle) {
            return None;
        }
        entry
            .spinner_since
            .map(|since| since + PENDING_SPINNER_DELAY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maple_agent::agent::AgentTaskState;

    fn snapshot(
        incarnation: &str,
        revision: u64,
        mode: AgentPermissionMode,
    ) -> TaskSettingsSnapshot {
        TaskSettingsSnapshot {
            incarnation: incarnation.to_owned(),
            revision,
            settings: TaskSettingsValues {
                permission_mode: mode,
            },
        }
    }

    fn summary(id: &str, revision: u64, mode: AgentPermissionMode) -> AgentSessionSummary {
        AgentSessionSummary {
            id: id.to_owned(),
            title: "Task".to_owned(),
            project_root: "/tmp".to_owned(),
            created_ms: 0,
            updated_ms: 0,
            message_count: 0,
            model: None,
            thinking_level: None,
            web_enabled: true,
            permission_mode: mode,
            config_revision: Some(revision),
            state: AgentTaskState::Active,
            acp: false,
        }
    }

    #[test]
    fn rapid_a_to_b_to_c_coalesces_and_flushes_strict_cas_in_order() {
        let mut store = SettingsStore::new();
        let t0 = Instant::now();
        store.observe_snapshot("t1", snapshot("inc-1", 1, AgentPermissionMode::Auto));

        // Pick FullAccess -> sends update at rev 1.
        let fx1 = store.pick_permission_mode("t1", AgentPermissionMode::FullAccess, t0, true, true);
        let req1 = match fx1.as_slice() {
            [SettingsEffect::SendUpdate(req)] => req.clone(),
            other => panic!("expected SendUpdate, got {other:?}"),
        };
        assert_eq!(req1.base_revision, 1);
        assert_eq!(req1.expected_incarnation, "inc-1");
        assert_eq!(
            req1.patch.permission_mode,
            Some(AgentPermissionMode::FullAccess)
        );

        // While saving, user picks ReadOnly -> coalesced into `next`, no second RPC yet.
        let fx2 = store.pick_permission_mode(
            "t1",
            AgentPermissionMode::ReadOnly,
            t0 + Duration::from_millis(50),
            true,
            true,
        );
        assert!(fx2.is_empty());

        // Chip shows desired ReadOnly, confirmed Auto, intermediate FullAccess!
        let chip = store.chip_view(
            Some("t1"),
            AgentPermissionMode::Auto,
            t0 + Duration::from_millis(300),
            true,
        );
        assert_eq!(chip.displayed_mode, AgentPermissionMode::ReadOnly);
        assert_eq!(chip.confirmed_mode, AgentPermissionMode::Auto);
        assert_eq!(
            chip.intermediate_mode,
            Some(AgentPermissionMode::FullAccess)
        );
        assert!(chip.is_pending);
        assert!(chip.spinner_due);
        assert_eq!(store.send_gate("t1", true), SendSettingsGate::PendingChange);

        // First write applies at rev 2 -> automatically flushes queued ReadOnly at rev 2.
        let fx3 = store.on_update_applied(
            "t1",
            req1.operation_id.as_deref().unwrap(),
            snapshot("inc-1", 2, AgentPermissionMode::FullAccess),
            t0 + Duration::from_millis(320),
            true,
        );
        let req2 = match fx3.as_slice() {
            [SettingsEffect::SendUpdate(req)] => req.clone(),
            other => panic!("expected queued SendUpdate, got {other:?}"),
        };
        assert_eq!(req2.base_revision, 2);
        assert_eq!(
            req2.patch.permission_mode,
            Some(AgentPermissionMode::ReadOnly)
        );

        // Second write applies at rev 3 -> settles to Idle, send gate Ready.
        let fx4 = store.on_update_applied(
            "t1",
            req2.operation_id.as_deref().unwrap(),
            snapshot("inc-1", 3, AgentPermissionMode::ReadOnly),
            t0 + Duration::from_millis(350),
            true,
        );
        assert!(fx4.is_empty());
        assert!(!store.is_pending("t1"));
        assert_eq!(
            store.send_gate("t1", true),
            SendSettingsGate::Ready(SettingsPrecondition {
                incarnation: "inc-1".to_owned(),
                revision: 3,
                permission_mode: AgentPermissionMode::ReadOnly,
            })
        );
    }

    #[test]
    fn bounce_back_a_to_b_to_a_while_saving_works_without_bypass() {
        let mut store = SettingsStore::new();
        let t0 = Instant::now();
        store.observe_snapshot("t1", snapshot("inc-1", 1, AgentPermissionMode::Auto));

        let fx1 = store.pick_permission_mode("t1", AgentPermissionMode::FullAccess, t0, true, true);
        let op1 = match &fx1[0] {
            SettingsEffect::SendUpdate(req) => req.operation_id.clone().unwrap(),
            other => panic!("expected SendUpdate, got {other:?}"),
        };

        // User immediately clicks back to Auto while FullAccess is saving.
        assert!(
            store
                .pick_permission_mode("t1", AgentPermissionMode::Auto, t0, true, true)
                .is_empty()
        );
        let chip = store.chip_view(Some("t1"), AgentPermissionMode::Auto, t0, true);
        assert_eq!(chip.displayed_mode, AgentPermissionMode::Auto);
        assert_eq!(
            chip.intermediate_mode,
            Some(AgentPermissionMode::FullAccess)
        );
        assert!(chip.is_pending);

        // FullAccess commits at rev 2 -> immediately sends Auto at rev 2!
        let fx2 = store.on_update_applied(
            "t1",
            &op1,
            snapshot("inc-1", 2, AgentPermissionMode::FullAccess),
            t0,
            true,
        );
        let req2 = match fx2.as_slice() {
            [SettingsEffect::SendUpdate(req)] => req.clone(),
            other => panic!("expected bounce-back SendUpdate, got {other:?}"),
        };
        assert_eq!(req2.base_revision, 2);
        assert_eq!(req2.patch.permission_mode, Some(AgentPermissionMode::Auto));
    }

    #[test]
    fn strict_cas_conflict_installs_truth_drops_queued_next_and_stays_clickable() {
        let mut store = SettingsStore::new();
        let t0 = Instant::now();
        store.observe_snapshot("t1", snapshot("inc-1", 1, AgentPermissionMode::Auto));

        // Even a downgrade (Auto -> ReadOnly) uses uniform Strict CAS with zero bypass.
        let fx1 = store.pick_permission_mode("t1", AgentPermissionMode::ReadOnly, t0, true, true);
        let op1 = match &fx1[0] {
            SettingsEffect::SendUpdate(req) => req.operation_id.clone().unwrap(),
            other => panic!("expected SendUpdate, got {other:?}"),
        };
        // Queue another pick before conflict lands.
        store.pick_permission_mode("t1", AgentPermissionMode::FullAccess, t0, true, true);

        // Another computer won at rev 2 (FullAccess). Host rejects our stale rev 1.
        let fx2 = store.on_update_conflict(
            "t1",
            &op1,
            TaskSettingsRejectionReason::RevisionConflict,
            snapshot("inc-1", 2, AgentPermissionMode::FullAccess),
        );
        assert_eq!(
            fx2,
            vec![SettingsEffect::ShowConflictNotice {
                task_id: "t1".to_owned(),
                authoritative: AgentPermissionMode::FullAccess,
                reason: TaskSettingsRejectionReason::RevisionConflict,
            }]
        );
        assert!(!store.is_pending("t1"));
        assert_eq!(
            store.send_gate("t1", true),
            SendSettingsGate::Ready(SettingsPrecondition {
                incarnation: "inc-1".to_owned(),
                revision: 2,
                permission_mode: AgentPermissionMode::FullAccess,
            })
        );

        // Immediately clickable again against rev 2 without any manual refresh!
        let fx3 = store.pick_permission_mode("t1", AgentPermissionMode::ReadOnly, t0, true, true);
        let req3 = match fx3.as_slice() {
            [SettingsEffect::SendUpdate(req)] => req.clone(),
            other => panic!("expected immediate retry SendUpdate, got {other:?}"),
        };
        assert_eq!(req3.base_revision, 2);
        assert_eq!(
            req3.patch.permission_mode,
            Some(AgentPermissionMode::ReadOnly)
        );
    }

    #[test]
    fn timeout_and_disconnect_retire_base_revision_and_flush_new_pick_only_when_retired() {
        let mut store = SettingsStore::new();
        let t0 = Instant::now();
        store.observe_snapshot("t1", snapshot("inc-1", 4, AgentPermissionMode::Auto));

        let fx1 = store.pick_permission_mode("t1", AgentPermissionMode::FullAccess, t0, true, true);
        let op1 = match &fx1[0] {
            SettingsEffect::SendUpdate(req) => req.operation_id.clone().unwrap(),
            other => panic!("expected SendUpdate, got {other:?}"),
        };

        // Disconnect while saving -> moves to WaitingForConnection; user picks ReadOnly.
        store.on_disconnected();
        store.pick_permission_mode("t1", AgentPermissionMode::ReadOnly, t0, false, true);
        assert!(store.has_waiting_resolutions());
        assert_eq!(store.send_gate("t1", true), SendSettingsGate::PendingChange);

        // Reconnect snapshot still has rev 4 -> must retire rev 4!
        assert!(
            store
                .observe_snapshot("t1", snapshot("inc-1", 4, AgentPermissionMode::Auto))
                .is_empty()
        );
        let fx_res = store.flush_pending_resolutions();
        let res_req = match fx_res.as_slice() {
            [SettingsEffect::SendResolve(req)] => req.clone(),
            other => panic!("expected SendResolve, got {other:?}"),
        };
        assert_eq!(res_req.lost_base_revision, 4);
        assert_eq!(res_req.expected_incarnation, "inc-1");

        // Case 1: Host retires rev 4 -> rev 5 (retired: true) -> flushes queued ReadOnly at rev 5!
        let fx_next = store.on_resolve_result(
            "t1",
            res_req.operation_id.as_deref().unwrap(),
            AgentResolveTaskSettingsResult {
                snapshot: snapshot("inc-1", 5, AgentPermissionMode::Auto),
                session: summary("t1", 5, AgentPermissionMode::Auto),
                retired: true,
            },
            t0,
            true,
        );
        let req2 = match fx_next.as_slice() {
            [SettingsEffect::SendUpdate(req)] => req.clone(),
            other => panic!("expected SendUpdate after retired=true, got {other:?}"),
        };
        assert_eq!(req2.base_revision, 5);
        assert_eq!(
            req2.patch.permission_mode,
            Some(AgentPermissionMode::ReadOnly)
        );
        let _ = op1;
    }

    #[test]
    fn resolve_not_retired_never_silently_overwrites_with_queued_pick() {
        let mut store = SettingsStore::new();
        let t0 = Instant::now();
        store.observe_snapshot("t1", snapshot("inc-1", 4, AgentPermissionMode::Auto));

        let fx1 = store.pick_permission_mode("t1", AgentPermissionMode::FullAccess, t0, true, true);
        let op1 = match &fx1[0] {
            SettingsEffect::SendUpdate(req) => req.operation_id.clone().unwrap(),
            other => panic!("expected SendUpdate, got {other:?}"),
        };
        let fx_res = store.on_update_uncertain("t1", &op1, true);
        let res_op = match &fx_res[0] {
            SettingsEffect::SendResolve(req) => req.operation_id.clone().unwrap(),
            other => panic!("expected SendResolve, got {other:?}"),
        };
        // User queues ReadOnly while resolving.
        store.pick_permission_mode("t1", AgentPermissionMode::ReadOnly, t0, true, true);

        // Host replies retired=false at rev 5 (FullAccess already committed or set elsewhere).
        let fx_done = store.on_resolve_result(
            "t1",
            &res_op,
            AgentResolveTaskSettingsResult {
                snapshot: snapshot("inc-1", 5, AgentPermissionMode::FullAccess),
                session: summary("t1", 5, AgentPermissionMode::FullAccess),
                retired: false,
            },
            t0,
            true,
        );
        // Must NOT send ReadOnly silently; surfaces authoritative truth for the user to confirm.
        assert_eq!(
            fx_done,
            vec![SettingsEffect::ShowConflictNotice {
                task_id: "t1".to_owned(),
                authoritative: AgentPermissionMode::FullAccess,
                reason: TaskSettingsRejectionReason::RevisionConflict,
            }]
        );
        assert!(!store.is_pending("t1"));
    }

    #[test]
    fn stale_lower_revision_event_is_ignored_and_incarnation_rotation_resets_cleanly() {
        let mut store = SettingsStore::new();
        let t0 = Instant::now();
        store.observe_snapshot("t1", snapshot("inc-1", 5, AgentPermissionMode::FullAccess));

        // Stale out-of-order SessionUpdated with rev 3 on same incarnation is ignored!
        store.observe_session_summary(&summary("t1", 3, AgentPermissionMode::ReadOnly));
        assert_eq!(
            store.send_gate("t1", true),
            SendSettingsGate::Ready(SettingsPrecondition {
                incarnation: "inc-1".to_owned(),
                revision: 5,
                permission_mode: AgentPermissionMode::FullAccess,
            })
        );

        // Start a save, then host store incarnates anew (rev restarts at 0!).
        let _ = store.pick_permission_mode("t1", AgentPermissionMode::Auto, t0, true, true);
        let fx = store.observe_snapshot("t1", snapshot("inc-2", 0, AgentPermissionMode::ReadOnly));
        assert!(fx.iter().any(|effect| matches!(
            effect,
            SettingsEffect::ShowConflictNotice {
                reason: TaskSettingsRejectionReason::IncarnationMismatch,
                ..
            }
        )));
        assert!(!store.is_pending("t1"));
        assert_eq!(
            store.send_gate("t1", true),
            SendSettingsGate::Ready(SettingsPrecondition {
                incarnation: "inc-2".to_owned(),
                revision: 0,
                permission_mode: AgentPermissionMode::ReadOnly,
            })
        );
    }

    #[test]
    fn unsupported_remote_host_blocks_writes_and_sends_and_marks_chip_read_only() {
        let mut store = SettingsStore::new();
        let t0 = Instant::now();
        store.observe_session_summary(&summary("t1", 0, AgentPermissionMode::Auto));

        assert_eq!(
            store.pick_permission_mode("t1", AgentPermissionMode::FullAccess, t0, true, false),
            vec![SettingsEffect::ShowUnsupportedRemoteHostNotice]
        );
        assert_eq!(
            store.send_gate("t1", false),
            SendSettingsGate::UnsupportedRemoteHost
        );
        let chip = store.chip_view(Some("t1"), AgentPermissionMode::ReadOnly, t0, false);
        assert_eq!(chip.displayed_mode, AgentPermissionMode::Auto);
        assert!(chip.read_only_unsupported);
        assert!(!chip.is_pending);
    }

    #[test]
    fn coalesced_next_conflicts_instead_of_rebasing_over_intervening_remote_change() {
        let mut store = SettingsStore::new();
        let t0 = Instant::now();
        store.observe_snapshot("t1", snapshot("inc-1", 0, AgentPermissionMode::ReadOnly));

        // Window A starts Auto (base 0) and queues FullAccess.
        let fx1 = store.pick_permission_mode("t1", AgentPermissionMode::Auto, t0, true, true);
        let op1 = match &fx1[0] {
            SettingsEffect::SendUpdate(req) => req.operation_id.clone().unwrap(),
            other => panic!("expected SendUpdate, got {other:?}"),
        };
        assert!(
            store
                .pick_permission_mode("t1", AgentPermissionMode::FullAccess, t0, true, true)
                .is_empty()
        );

        // Window B tightens to ReadOnly at rev 2, and its SessionUpdated arrives
        // at Window A BEFORE Window A's own Applied(rev 1) reply!
        let _ = store.observe_snapshot("t1", snapshot("inc-1", 2, AgentPermissionMode::ReadOnly));

        // Now Window A's Applied(rev 1, Auto) arrives: it must NOT rebase
        // FullAccess onto rev 2 — it must surface a conflict and keep ReadOnly!
        let fx2 = store.on_update_applied(
            "t1",
            &op1,
            snapshot("inc-1", 1, AgentPermissionMode::Auto),
            t0,
            true,
        );
        assert!(
            !fx2.iter()
                .any(|e| matches!(e, SettingsEffect::SendUpdate(_))),
            "coalesced pick must never rebase onto a newer remote revision: {fx2:?}"
        );
        assert!(fx2.iter().any(|e| matches!(
            e,
            SettingsEffect::ShowConflictNotice {
                authoritative: AgentPermissionMode::ReadOnly,
                reason: TaskSettingsRejectionReason::RevisionConflict,
                ..
            }
        )));
        assert!(!store.is_pending("t1"));
    }

    #[test]
    fn resolving_keeps_queued_pick_when_own_retirement_session_updated_arrives_first() {
        let mut store = SettingsStore::new();
        let t0 = Instant::now();
        store.observe_snapshot("t1", snapshot("inc-1", 1, AgentPermissionMode::Auto));

        // Pick FullAccess (lost), queue ReadOnly while retiring.
        let fx1 = store.pick_permission_mode("t1", AgentPermissionMode::FullAccess, t0, true, true);
        let op1 = match &fx1[0] {
            SettingsEffect::SendUpdate(req) => req.operation_id.clone().unwrap(),
            other => panic!("expected SendUpdate, got {other:?}"),
        };
        let fx_res = store.on_update_uncertain("t1", &op1, true);
        let res_op = match &fx_res[0] {
            SettingsEffect::SendResolve(req) => req.operation_id.clone().unwrap(),
            other => panic!("expected SendResolve, got {other:?}"),
        };
        assert!(
            store
                .pick_permission_mode("t1", AgentPermissionMode::ReadOnly, t0, true, true)
                .is_empty()
        );

        // Host broadcasts retirement's SessionUpdated (rev = lost_base + 1 = 2)
        // BEFORE the resolve RPC reply lands: must NOT drop queued ReadOnly!
        let fx_ev = store.observe_snapshot("t1", snapshot("inc-1", 2, AgentPermissionMode::Auto));
        assert!(
            fx_ev.is_empty(),
            "own retirement broadcast must keep Resolving open: {fx_ev:?}"
        );
        assert!(store.is_pending("t1"));

        // Now resolve reply (retired: true, rev 2) lands -> flushes queued ReadOnly!
        let fx_reply = store.on_resolve_result(
            "t1",
            &res_op,
            AgentResolveTaskSettingsResult {
                retired: true,
                snapshot: snapshot("inc-1", 2, AgentPermissionMode::Auto),
                session: summary("t1", 2, AgentPermissionMode::Auto),
            },
            t0,
            true,
        );
        assert!(matches!(
            fx_reply.as_slice(),
            [SettingsEffect::SendUpdate(req)]
                if req.base_revision == 2
                    && req.patch.permission_mode == Some(AgentPermissionMode::ReadOnly)
        ));
    }

    #[test]
    fn historical_receipt_snapshot_never_rolls_back_current_incarnation() {
        let mut store = SettingsStore::new();
        store.observe_snapshot("t1", snapshot("inc-new", 3, AgentPermissionMode::ReadOnly));
        store.observe_snapshot("t2", snapshot("inc-new", 1, AgentPermissionMode::Auto));

        let fx = store.observe_receipt_snapshot(
            "t1",
            snapshot("inc-old", 9, AgentPermissionMode::FullAccess),
        );
        assert_eq!(
            fx,
            vec![SettingsEffect::NeedSnapshot {
                task_id: "t1".into()
            }]
        );
        assert_eq!(store.current_incarnation(), Some("inc-new"));
        assert_eq!(
            store.send_gate("t2", true),
            SendSettingsGate::Ready(SettingsPrecondition {
                incarnation: "inc-new".into(),
                revision: 1,
                permission_mode: AgentPermissionMode::Auto,
            })
        );
    }
}
