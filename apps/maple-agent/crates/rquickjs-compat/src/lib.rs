//! The part of the rquickjs 0.14 API that the pinned CUA driver uses, on
//! rquickjs-core 0.15.
//!
//! CUA requires rquickjs 0.14, whose QuickJS sources are affected by
//! RUSTSEC-2026-0709. The fix is only in 0.15, which removed
//! `Runtime::execute_pending_job`. This crate puts that method back and
//! re-exports the rest unchanged. Remove it, and its `[patch.crates-io]`
//! entry, once the pinned CUA revision requires rquickjs 0.15 or later.

use std::ops::Deref;

pub use rquickjs_core::*;

/// rquickjs-core's runtime, with 0.14's `execute_pending_job`.
pub struct Runtime {
    // Draining jobs needs a context in 0.15. It is created with the runtime,
    // before any memory limit, so a script that fills its heap cannot make
    // draining fail.
    drain: Context,
    inner: rquickjs_core::Runtime,
}

impl Runtime {
    pub fn new() -> Result<Self> {
        let inner = rquickjs_core::Runtime::new()?;
        let drain = Context::base(&inner)?;
        Ok(Self { drain, inner })
    }

    /// Run pending jobs up to the first that throws. `Ok(true)` when there
    /// were any, `Ok(false)` when the queue was empty.
    ///
    /// 0.14 ran one job a call. A caller that loops until `Ok(false)` sees
    /// the same jobs in the same order, and the same errors.
    pub fn execute_pending_job(&self) -> std::result::Result<bool, JobError> {
        let pending = self.inner.is_job_pending();
        self.drain.with(|ctx| ctx.drain_jobs())?;
        Ok(pending)
    }
}

impl Deref for Runtime {
    type Target = rquickjs_core::Runtime;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}
