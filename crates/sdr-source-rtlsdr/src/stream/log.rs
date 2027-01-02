//! Breaks in the stream of an RTL-SDR, and their log line.
//!
//! - `USB stream gap` (debug): samples may be missing before a transfer that
//!   the reader passes on. The next block has a new `segment` in the health
//!   line. `gap_ms` is from when the reader saw the break to that transfer.
//!
//! The `reason` is what came first: `read_timeout`, `empty_read`,
//! `odd_transfer` (half a pair of samples was cut off), or `ring_full` (the
//! app did not take the samples in time). `failed_reads` are the reads in
//! the gap that brought nothing. A run of them that does not end has no such
//! line, but the warning that the reader gives up.
//!
//! One line is written in a second. `suppressed` is how many gaps had none
//! since the last line.

use std::time::Instant;

use sdr_types::diag::{self, RateLimit};

pub(super) const TIMEOUT: &str = "read_timeout";
pub(super) const EMPTY: &str = "empty_read";
const ODD: &str = "odd_transfer";
pub(super) const RING_FULL: &str = "ring_full";

/// The most lines in one window of a [`RateLimit`].
const MAX_LINES_PER_WINDOW: u32 = 1;

/// Whether the stream is broken before the next transfer, and since when.
pub(super) struct Gap {
    open: bool,
    /// Only if somebody listens.
    began: Option<(&'static str, Instant)>,
    failed_reads: u32,
    limit: RateLimit,
}

impl Gap {
    pub(super) const fn new() -> Self {
        Self {
            open: false,
            began: None,
            failed_reads: 0,
            limit: RateLimit::per_window(MAX_LINES_PER_WINDOW),
        }
    }

    /// Call for each cause of a break. The first one counts.
    pub(super) fn open(&mut self, reason: &'static str) {
        if std::mem::replace(&mut self.open, true) {
            return;
        }
        self.began = is_enabled().then(|| (reason, Instant::now()));
    }

    pub(super) fn read_failed(&mut self, reason: &'static str) {
        self.open(reason);
        self.failed_reads = self.failed_reads.saturating_add(1);
    }

    /// Call with each transfer that is passed on, and whether it was `odd`.
    /// Returns whether the stream is broken before it.
    pub(super) fn close(&mut self, odd: bool) -> bool {
        if odd {
            self.open(ODD);
        }
        let failed_reads = std::mem::take(&mut self.failed_reads);
        if let Some((reason, began)) = self.began.take() {
            let now = Instant::now();
            if let Some(suppressed) = self.limit.admit(now) {
                let gap = now.saturating_duration_since(began);
                tracing::debug!(
                    target: diag::SOURCE,
                    reason,
                    failed_reads,
                    gap_ms = u64::try_from(gap.as_millis()).unwrap_or(u64::MAX),
                    suppressed,
                    "USB stream gap"
                );
            }
        }
        if self.limit.is_pending() && !is_enabled() {
            self.limit.forget();
        }
        std::mem::take(&mut self.open)
    }
}

fn is_enabled() -> bool {
    tracing::enabled!(target: diag::SOURCE, tracing::Level::DEBUG)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdr_types::log_capture::capture;

    #[test]
    fn gaps_from_before_a_pause_of_the_log_are_not_told() {
        let mut gap = Gap::new();
        let mut gaps = |filter, number| {
            let run = || {
                for _ in 0..number {
                    gap.open(TIMEOUT);
                    gap.close(false);
                }
                gap.close(false);
            };
            (capture(filter, run).1.len(), gap.limit.is_pending())
        };
        assert_eq!(gaps("info,diag=debug", 3), (1, true));
        assert_eq!(gaps("info", 0), (0, false));
    }
}
