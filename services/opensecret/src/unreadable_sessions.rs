//! Process-local counters for `auth_sessions` rows that fail AEAD open.
//!
//! The counters carry no row data, keys, or user identifiers; they exist so
//! operators can alert on the rate of unreadable session material without
//! logging any record contents. Names match the metric identifiers emitted in
//! the accompanying `tracing` events.

use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const UNREADABLE_DELETED_TOTAL: &str = "auth_sessions_unreadable_deleted_total";
pub(crate) const UNREADABLE_SKIPPED_TOTAL: &str = "auth_sessions_unreadable_skipped_total";

static UNREADABLE_DELETED: AtomicU64 = AtomicU64::new(0);
static UNREADABLE_SKIPPED: AtomicU64 = AtomicU64::new(0);

/// Record that `count` unreadable rows were deleted inside a transaction.
pub(crate) fn record_unreadable_deleted(count: u64) {
    if count == 0 {
        return;
    }
    UNREADABLE_DELETED.fetch_add(count, Ordering::Relaxed);
    tracing::warn!(
        metric = UNREADABLE_DELETED_TOTAL,
        count,
        "deleted unreadable auth_sessions rows during bulk revocation"
    );
}

/// Record that an unreadable row was skipped or denied.
pub(crate) fn record_unreadable_skipped() {
    UNREADABLE_SKIPPED.fetch_add(1, Ordering::Relaxed);
    tracing::warn!(
        metric = UNREADABLE_SKIPPED_TOTAL,
        "skipped unreadable auth_sessions row"
    );
}

#[cfg(test)]
pub(crate) fn unreadable_deleted_total() -> u64 {
    UNREADABLE_DELETED.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn unreadable_skipped_total() -> u64 {
    UNREADABLE_SKIPPED.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn reset_unreadable_counters_for_test() {
    UNREADABLE_DELETED.store(0, Ordering::Relaxed);
    UNREADABLE_SKIPPED.store(0, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_increment_and_reset() {
        reset_unreadable_counters_for_test();
        assert_eq!(unreadable_deleted_total(), 0);
        assert_eq!(unreadable_skipped_total(), 0);
        record_unreadable_deleted(3);
        record_unreadable_skipped();
        record_unreadable_skipped();
        assert_eq!(unreadable_deleted_total(), 3);
        assert_eq!(unreadable_skipped_total(), 2);
        record_unreadable_deleted(0);
        assert_eq!(unreadable_deleted_total(), 3);
        reset_unreadable_counters_for_test();
        assert_eq!(unreadable_deleted_total(), 0);
        assert_eq!(unreadable_skipped_total(), 0);
    }
}
