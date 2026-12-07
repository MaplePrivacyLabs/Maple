use std::time::{Duration, Instant};

pub(crate) const LOG_TARGET: &str = "maple_stream_progress";
pub(crate) const SLOW_STREAM_GAP: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(crate) struct StreamProgress {
    count: u64,
    last: Option<Instant>,
    longest_gap: Duration,
}

impl StreamProgress {
    pub(crate) fn advance(&mut self, started: Instant, now: Instant) {
        self.longest_gap = self.longest_gap.max(now - self.last.unwrap_or(started));
        self.count += 1;
        self.last = Some(now);
    }

    pub(crate) fn snapshot(&self, started: Instant, now: Instant) -> ProgressSnapshot {
        let idle = now - self.last.unwrap_or(started);
        ProgressSnapshot {
            count: self.count,
            idle_ms: idle.as_millis() as u64,
            max_gap_ms: self.longest_gap.max(idle).as_millis() as u64,
        }
    }
}

pub(crate) struct ProgressSnapshot {
    pub(crate) count: u64,
    // If no data arrived, idle is measured from the start of this observation.
    pub(crate) idle_ms: u64,
    pub(crate) max_gap_ms: u64,
}
