//! Application-level connection and bootstrap recovery supervisor.
//!
//! Zero GPUI dependency. Eliminates every unrecoverable "wedged" connection
//! state on desktop and paired remote computers:
//! - Only `RemoteAccessEnded` is terminal (revoked pairing / protocol refusal).
//! - `HostDisconnected` is non-terminal (`UnavailableWaiting`): it surfaces a
//!   calm status notice without ever asking the user to reopen Maple, and
//!   recovers automatically the instant `HostReconnected` arrives.
//! - Failed `recover_host` / bootstrap calls schedule exponential backoff with
//!   deterministic jitter for BOTH visible AND `navigation_only` screens so
//!   transient boot/IO errors self-heal automatically.
//! - Every successful recovery triggers settings conditional-retirement flush,
//!   unresolved send receipt reconciliation (`resolve_send`), and prepared
//!   upload dispatch.

use std::time::{Duration, Instant};

const BASE_RETRY_MS: u64 = 1_000;
const MAX_RETRY_MS: u64 = 30_000;
const NAVIGATION_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
/// A held Reload key repeats many times a second; one snapshot answers them.
const RELOAD_INTERVAL: Duration = Duration::from_secs(1);

/// High-level connectivity phase for one host connection (local or paired peer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ConnectionState {
    Connected,
    /// Transport lost and actively reconnecting within the quiet grace window.
    Reconnecting,
    /// Outage lasted past the quiet grace window or a bootstrap reload failed.
    /// Non-terminal: automatic recovery keeps running in the background.
    UnavailableWaiting,
    /// Explicitly ended by remote access revocation, unpairing, or fatal
    /// protocol refusal (`RemoteAccessEnded`). The ONLY terminal state.
    TerminalEnded(String),
}

/// Actions emitted by [`RecoverySupervisor`] for `ChatScreen` to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RecoveryAction {
    StartRecoverySnapshot,
    ScheduleRetryAfter(Duration),
    ReconcileSettings,
    CheckUnresolvedSends,
    DispatchPreparedUploads,
    RefreshRoots,
}

/// Pure deterministic state machine driving host connection and bootstrap recovery.
#[derive(Debug, Clone)]
pub(super) struct RecoverySupervisor {
    state: ConnectionState,
    epoch: u64,
    store_maintenance: bool,
    recovery_in_flight: bool,
    retry_attempt: u32,
    next_retry_at: Option<Instant>,
    next_navigation_refresh_at: Instant,
    last_reload_at: Option<Instant>,
    /// The snapshot in flight answers a reload, not a reconnect.
    reload_requested: bool,
    peer_seed: u64,
}

impl RecoverySupervisor {
    pub(super) fn new(now: Instant, peer_seed: u64) -> Self {
        Self {
            state: ConnectionState::Connected,
            epoch: 0,
            store_maintenance: false,
            recovery_in_flight: false,
            retry_attempt: 0,
            next_retry_at: None,
            next_navigation_refresh_at: now + NAVIGATION_REFRESH_INTERVAL,
            last_reload_at: None,
            reload_requested: false,
            peer_seed,
        }
    }

    #[cfg(test)]
    pub(super) fn state(&self) -> &ConnectionState {
        &self.state
    }

    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(super) fn store_maintenance(&self) -> bool {
        self.store_maintenance
    }

    pub(super) fn set_store_maintenance(&mut self, active: bool) {
        self.store_maintenance = active;
        if active {
            self.epoch = self.epoch.wrapping_add(1);
            self.recovery_in_flight = false;
            self.next_retry_at = None;
            self.reload_requested = false;
        }
    }

    /// Whether the snapshot in flight was asked for by the user, with the
    /// host connected throughout, so its tasks never stopped.
    pub(super) fn reload_requested(&self) -> bool {
        self.reload_requested
    }

    pub(super) fn is_terminal_ended(&self) -> bool {
        matches!(self.state, ConnectionState::TerminalEnded(_))
    }

    #[cfg(test)]
    pub(super) fn terminal_reason(&self) -> Option<&str> {
        match &self.state {
            ConnectionState::TerminalEnded(reason) => Some(reason.as_str()),
            _ => None,
        }
    }

    pub(super) fn is_unavailable(&self) -> bool {
        !matches!(self.state, ConnectionState::Connected)
            || self.recovery_in_flight
            || self.store_maintenance
    }

    /// True when the quiet header spinner should render. Matches the existing
    /// UI invariant that a visible `runtime_error` banner replaces the spinner
    /// rather than spinning beside it.
    pub(super) fn shows_reconnect_spinner(&self, has_runtime_error: bool) -> bool {
        self.is_unavailable() && !self.is_terminal_ended() && !has_runtime_error
    }

    /// Deterministic exponential backoff (`1s -> 2s -> 4s -> 8s -> 16s -> 30s`)
    /// with ±20% jitter seeded by `(peer_seed, attempt)`.
    pub(super) fn retry_delay(attempt: u32, peer_seed: u64) -> Duration {
        let exp = attempt.min(5);
        let base_ms = (BASE_RETRY_MS.saturating_mul(1u64 << exp)).min(MAX_RETRY_MS);
        // SplitMix64 mixing step for pure, reproducible jitter without RNG state.
        let mut x = peer_seed ^ u64::from(attempt).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^= x >> 31;
        // Map to [-20%, +20%] of `base_ms`.
        let span = base_ms / 5;
        let jittered = if span == 0 {
            base_ms
        } else {
            let offset = x % (span.saturating_mul(2).saturating_add(1));
            base_ms.saturating_sub(span).saturating_add(offset)
        };
        Duration::from_millis(jittered.max(200))
    }

    pub(super) fn on_host_reconnecting(&mut self) {
        if self.is_terminal_ended() {
            return;
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.state = ConnectionState::Reconnecting;
        self.recovery_in_flight = false;
        self.next_retry_at = None;
        self.reload_requested = false;
    }

    /// Non-terminal outage notice emitted after the quiet reconnect grace
    /// window elapses. Never sets `TerminalEnded`; transport recovery continues
    /// in the background and `on_host_reconnected` restores cleanly.
    pub(super) fn on_host_disconnected(&mut self) {
        if self.is_terminal_ended() {
            return;
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.state = ConnectionState::UnavailableWaiting;
        self.recovery_in_flight = false;
        self.next_retry_at = None;
        self.reload_requested = false;
    }

    pub(super) fn on_remote_access_ended(&mut self, reason: String) {
        self.epoch = self.epoch.wrapping_add(1);
        self.state = ConnectionState::TerminalEnded(reason);
        self.recovery_in_flight = false;
        self.next_retry_at = None;
        self.reload_requested = false;
    }

    pub(super) fn on_host_reconnected(&mut self) -> Vec<RecoveryAction> {
        if self.is_terminal_ended() || self.store_maintenance {
            return Vec::new();
        }
        self.retry_attempt = 0;
        self.next_retry_at = None;
        vec![RecoveryAction::StartRecoverySnapshot]
    }

    /// The user asked to reload. A connected host is read again and a failed
    /// reload waiting out its backoff retries now. A snapshot in flight
    /// already answers the request, and a lost transport reconnects by itself.
    pub(super) fn on_reload_requested(&mut self, now: Instant) -> Vec<RecoveryAction> {
        let connected = matches!(self.state, ConnectionState::Connected);
        if self.is_terminal_ended()
            || self.store_maintenance
            || self.recovery_in_flight
            || self
                .last_reload_at
                .is_some_and(|at| now.saturating_duration_since(at) < RELOAD_INTERVAL)
            || !(connected || self.next_retry_at.is_some())
        {
            return Vec::new();
        }
        self.last_reload_at = Some(now);
        // A retry after a reconnect may be reading a host that restarted.
        self.reload_requested |= connected;
        vec![RecoveryAction::StartRecoverySnapshot]
    }

    /// Mark the start of a `recover_host` snapshot load and return its epoch.
    pub(super) fn begin_recovery_snapshot(&mut self) -> u64 {
        self.epoch = self.epoch.wrapping_add(1);
        self.recovery_in_flight = true;
        self.next_retry_at = None;
        if !self.is_terminal_ended() && matches!(self.state, ConnectionState::Connected) {
            self.state = ConnectionState::Reconnecting;
        }
        self.epoch
    }

    /// Mark a `recover_host` snapshot load successful for `epoch`.
    pub(super) fn on_recovery_succeeded(
        &mut self,
        epoch: u64,
        now: Instant,
    ) -> Vec<RecoveryAction> {
        if self.epoch != epoch || self.is_terminal_ended() {
            return Vec::new();
        }
        self.state = ConnectionState::Connected;
        self.recovery_in_flight = false;
        self.reload_requested = false;
        self.retry_attempt = 0;
        self.next_retry_at = None;
        self.next_navigation_refresh_at = now + NAVIGATION_REFRESH_INTERVAL;
        vec![
            RecoveryAction::ReconcileSettings,
            RecoveryAction::CheckUnresolvedSends,
            RecoveryAction::DispatchPreparedUploads,
        ]
    }

    /// Mark a `recover_host` snapshot load failed for `epoch`. Transitions to
    /// non-terminal `UnavailableWaiting` and schedules an automatic backoff
    /// retry so neither visible nor background catalog screens ever wedge.
    pub(super) fn on_recovery_failed(&mut self, epoch: u64, now: Instant) -> Vec<RecoveryAction> {
        if self.epoch != epoch || self.is_terminal_ended() || self.store_maintenance {
            return Vec::new();
        }
        self.state = ConnectionState::UnavailableWaiting;
        self.recovery_in_flight = false;
        let delay = Self::retry_delay(self.retry_attempt, self.peer_seed);
        self.retry_attempt = self.retry_attempt.saturating_add(1);
        self.next_retry_at = Some(now + delay);
        vec![RecoveryAction::ScheduleRetryAfter(delay)]
    }

    /// Periodic tick or scheduled retry timer wakeup. Drives automatic retries
    /// for BOTH visible and `navigation_only` screens, periodic root refreshes,
    /// and settings/receipt reconciliation retries while connected.
    pub(super) fn on_tick(
        &mut self,
        now: Instant,
        navigation_only: bool,
        navigation_ready: bool,
        has_waiting_settings_resolutions: bool,
        has_unresolved_sends: bool,
    ) -> Vec<RecoveryAction> {
        if self.is_terminal_ended() || self.store_maintenance {
            return Vec::new();
        }
        if let Some(due) = self.next_retry_at {
            if now >= due && !self.recovery_in_flight {
                self.next_retry_at = None;
                return vec![RecoveryAction::StartRecoverySnapshot];
            }
            return Vec::new();
        }

        let mut actions = Vec::new();
        if matches!(self.state, ConnectionState::Connected) && !self.recovery_in_flight {
            if has_waiting_settings_resolutions {
                actions.push(RecoveryAction::ReconcileSettings);
            }
            if has_unresolved_sends {
                actions.push(RecoveryAction::CheckUnresolvedSends);
            }
        }

        if now >= self.next_navigation_refresh_at {
            self.next_navigation_refresh_at = now + NAVIGATION_REFRESH_INTERVAL;
            if navigation_only && !navigation_ready && !self.recovery_in_flight {
                actions.push(RecoveryAction::StartRecoverySnapshot);
            } else if matches!(self.state, ConnectionState::Connected) && !self.recovery_in_flight {
                actions.push(RecoveryAction::RefreshRoots);
            }
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_disconnected_is_non_terminal_and_recovers_cleanly_on_reconnect() {
        let t0 = Instant::now();
        let mut sup = RecoverySupervisor::new(t0, 42);

        sup.on_host_reconnecting();
        assert!(sup.is_unavailable());
        assert!(!sup.is_terminal_ended());
        assert!(sup.shows_reconnect_spinner(false));

        sup.on_host_disconnected();
        assert_eq!(sup.state(), &ConnectionState::UnavailableWaiting);
        assert!(!sup.is_terminal_ended());
        // With runtime_error banner visible, spinner is hidden (matches UI contract).
        assert!(!sup.shows_reconnect_spinner(true));

        // Host comes back later -> triggers recovery snapshot automatically!
        assert_eq!(
            sup.on_host_reconnected(),
            vec![RecoveryAction::StartRecoverySnapshot]
        );
        let epoch = sup.begin_recovery_snapshot();
        assert_eq!(
            sup.on_recovery_succeeded(epoch, t0 + Duration::from_secs(20)),
            vec![
                RecoveryAction::ReconcileSettings,
                RecoveryAction::CheckUnresolvedSends,
                RecoveryAction::DispatchPreparedUploads,
            ]
        );
        assert_eq!(sup.state(), &ConnectionState::Connected);
        assert!(!sup.is_unavailable());
    }

    #[test]
    fn repeated_bootstrap_failures_keep_retrying_with_capped_exponential_backoff() {
        let t0 = Instant::now();
        let mut sup = RecoverySupervisor::new(t0, 7);

        let mut now = t0;
        let mut delays = Vec::new();
        for _ in 0..7 {
            let epoch = sup.begin_recovery_snapshot();
            let actions = sup.on_recovery_failed(epoch, now);
            let delay = match actions.as_slice() {
                [RecoveryAction::ScheduleRetryAfter(delay)] => *delay,
                other => panic!("expected ScheduleRetryAfter, got {other:?}"),
            };
            assert!(delay >= Duration::from_millis(200));
            assert!(delay <= Duration::from_secs(36)); // 30s + 20% jitter ceiling
            delays.push(delay);
            assert!(!sup.is_terminal_ended());

            // Before deadline: tick does not fire prematurely.
            assert!(
                sup.on_tick(now + delay / 2, false, true, false, false)
                    .is_empty()
            );

            // At deadline: tick starts another recovery snapshot for BOTH
            // visible and navigation_only screens.
            now += delay;
            assert_eq!(
                sup.on_tick(now, false, true, false, false),
                vec![RecoveryAction::StartRecoverySnapshot]
            );
        }

        // Backoff grows from ~1s up to ~30s cap.
        assert!(delays[0] <= Duration::from_millis(1_300));
        assert!(delays[6] >= Duration::from_secs(24));

        // Eventually succeeds -> resets backoff and triggers full reconciliation.
        let epoch = sup.begin_recovery_snapshot();
        let recovered = sup.on_recovery_succeeded(epoch, now + Duration::from_secs(1));
        assert_eq!(
            recovered,
            vec![
                RecoveryAction::ReconcileSettings,
                RecoveryAction::CheckUnresolvedSends,
                RecoveryAction::DispatchPreparedUploads,
            ]
        );
        assert_eq!(sup.state(), &ConnectionState::Connected);
    }

    #[test]
    fn remote_access_ended_is_the_only_terminal_state_and_blocks_subsequent_retries() {
        let t0 = Instant::now();
        let mut sup = RecoverySupervisor::new(t0, 99);

        sup.on_remote_access_ended("This computer is no longer paired".to_owned());
        assert!(sup.is_terminal_ended());
        assert_eq!(
            sup.terminal_reason(),
            Some("This computer is no longer paired")
        );

        // Generic HostDisconnected afterward must not clear the terminal reason.
        sup.on_host_disconnected();
        assert_eq!(
            sup.terminal_reason(),
            Some("This computer is no longer paired")
        );
        assert!(sup.on_host_reconnected().is_empty());
        assert!(
            sup.on_tick(t0 + Duration::from_secs(60), false, false, true, true)
                .is_empty()
        );
    }

    #[test]
    fn connected_tick_retries_waiting_settings_resolutions_and_unresolved_sends() {
        let t0 = Instant::now();
        let mut sup = RecoverySupervisor::new(t0, 1);

        let actions = sup.on_tick(t0 + Duration::from_secs(5), false, true, true, true);
        assert_eq!(
            actions,
            vec![
                RecoveryAction::ReconcileSettings,
                RecoveryAction::CheckUnresolvedSends,
            ]
        );
    }

    #[test]
    fn reload_reads_a_connected_host_once_and_cuts_a_backoff_short() {
        let t0 = Instant::now();
        let mut sup = RecoverySupervisor::new(t0, 42);

        assert_eq!(
            sup.on_reload_requested(t0),
            vec![RecoveryAction::StartRecoverySnapshot]
        );
        let epoch = sup.begin_recovery_snapshot();
        assert!(sup.reload_requested());
        // A held key repeats the request. The snapshot in flight answers it,
        // and once that lands the next repeat does not start another at once.
        assert!(sup.on_reload_requested(t0 + RELOAD_INTERVAL).is_empty());
        sup.on_recovery_succeeded(epoch, t0);
        assert!(!sup.reload_requested());
        assert!(sup.on_reload_requested(t0 + RELOAD_INTERVAL / 2).is_empty());
        let t1 = t0 + RELOAD_INTERVAL;
        assert_eq!(
            sup.on_reload_requested(t1),
            vec![RecoveryAction::StartRecoverySnapshot]
        );

        // The failed reload is retried on request, not after its delay.
        let epoch = sup.begin_recovery_snapshot();
        assert!(matches!(
            sup.on_recovery_failed(epoch, t1)[..],
            [RecoveryAction::ScheduleRetryAfter(_)]
        ));
        assert_eq!(
            sup.on_reload_requested(t1 + RELOAD_INTERVAL),
            vec![RecoveryAction::StartRecoverySnapshot]
        );
        let epoch = sup.begin_recovery_snapshot();
        sup.on_recovery_succeeded(epoch, t1 + RELOAD_INTERVAL);
        assert!(!sup.is_unavailable());
    }

    #[test]
    fn reload_waits_for_a_lost_transport_and_respects_barriers() {
        let t0 = Instant::now();
        let mut sup = RecoverySupervisor::new(t0, 42);

        // A connection lost mid-reload comes back as a reconnect.
        sup.on_reload_requested(t0);
        sup.begin_recovery_snapshot();
        // No socket to ask: the transport's own reconnect starts the snapshot.
        sup.on_host_reconnecting();
        assert!(!sup.reload_requested());
        assert!(sup.on_reload_requested(t0 + RELOAD_INTERVAL).is_empty());
        sup.on_host_disconnected();
        assert!(sup.on_reload_requested(t0).is_empty());
        assert_eq!(sup.state(), &ConnectionState::UnavailableWaiting);

        // Cutting short the retry of a reconnect's own failed read is still
        // a reconnect: that host may have restarted and stopped its tasks.
        let mut sup = RecoverySupervisor::new(t0, 42);
        sup.on_host_reconnecting();
        sup.on_host_reconnected();
        let epoch = sup.begin_recovery_snapshot();
        sup.on_recovery_failed(epoch, t0);
        assert_eq!(
            sup.on_reload_requested(t0),
            vec![RecoveryAction::StartRecoverySnapshot]
        );
        assert!(!sup.reload_requested());

        let mut sup = RecoverySupervisor::new(t0, 42);
        sup.set_store_maintenance(true);
        assert!(sup.on_reload_requested(t0).is_empty());

        let mut sup = RecoverySupervisor::new(t0, 42);
        sup.on_remote_access_ended("revoked".into());
        assert!(sup.on_reload_requested(t0).is_empty());
        assert_eq!(sup.terminal_reason(), Some("revoked"));
    }
}
