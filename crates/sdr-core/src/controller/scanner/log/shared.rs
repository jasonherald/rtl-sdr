//! What the log of the sequential scanner and that of a cluster scan share:
//! the limit of lines that come in bursts, and the line of each rotation.

use std::time::{Duration, Instant};

use sdr_scanner::Pick;
use sdr_types::diag::{self, RateLimit};

/// The most `rotation` lines in one window of the limit.
const MAX_ROTATION_LINES: u32 = 1;

/// A limit for lines that each tell a new state. The last one that it holds
/// back is the state that is true, so that line is written after the burst.
pub(in crate::controller) struct Limited<T> {
    limit: RateLimit,
    held: Option<T>,
}

impl<T> Limited<T> {
    pub(in crate::controller) const fn per_window(max: u32) -> Self {
        Self {
            limit: RateLimit::per_window(max),
            held: None,
        }
    }

    /// Returns `line` if it may be written now, with how many were
    /// suppressed before it.
    pub(in crate::controller) fn offer(&mut self, line: T, now: Instant) -> Option<(T, u64)> {
        if let Some(suppressed) = self.limit.admit(now) {
            self.held = None;
            return Some((line, suppressed));
        }
        self.held = Some(line);
        None
    }

    /// Ask this before the time is read for [`Self::release`].
    pub(in crate::controller) fn is_holding(&self) -> bool {
        self.held.is_some()
    }

    /// The line that was held back, once its burst is over.
    pub(in crate::controller) fn release(&mut self, now: Instant) -> Option<(T, u64)> {
        if !self.limit.is_over(now) {
            return None;
        }
        let line = self.held.take()?;
        let suppressed = self.limit.admit(now)?;
        // This one is written after all.
        Some((line, suppressed.saturating_sub(1)))
    }

    /// The state that was held back is over.
    pub(in crate::controller) fn forget(&mut self) {
        self.held = None;
    }
}

/// Counts the visits of each rotation and writes its line.
pub(in crate::controller) struct Rotations {
    /// The `scan` of the line.
    scan: Option<&'static str>,
    running: Option<Rotation>,
    limit: RateLimit,
}

struct Rotation {
    since: Instant,
    visits: u32,
    priority_checks: u32,
    /// The stops on a carrier, of which a visit to a window can have several.
    stops: u32,
}

impl Rotations {
    pub(in crate::controller) const fn of(scan: Option<&'static str>) -> Self {
        Self {
            scan,
            running: None,
            limit: RateLimit::per_window(MAX_ROTATION_LINES),
        }
    }

    /// Call when a visit is over.
    pub(in crate::controller) fn left(&mut self, pick: Pick, stops: u32) {
        if let Some(rotation) = &mut self.running {
            rotation.visits += 1;
            rotation.priority_checks += u32::from(pick == Pick::PriorityCheck);
            rotation.stops += stops;
        }
    }

    /// Call with each new visit. Writes the rotation that is over with it.
    pub(in crate::controller) fn arrived(&mut self, pick: Pick, now: Instant) {
        if pick != Pick::NewRotation {
            return;
        }
        let rotation = self.running.replace(Rotation {
            since: now,
            visits: 0,
            priority_checks: 0,
            stops: 0,
        });
        if let Some(rotation) = rotation
            && let Some(suppressed) = self.limit.admit(now)
        {
            tracing::debug!(
                target: diag::SCAN,
                scan = self.scan,
                rotation_ms = millis(now, rotation.since),
                visits = rotation.visits,
                priority_checks = rotation.priority_checks,
                stops = rotation.stops,
                suppressed,
                "rotation"
            );
        }
    }

    /// The running one is cut short, and gets no line.
    pub(in crate::controller) fn forget(&mut self) {
        self.running = None;
    }

    /// Leave a pause out of the time.
    pub(in crate::controller) fn shift(&mut self, pause: Duration) {
        if let Some(rotation) = &mut self.running {
            rotation.since += pause;
        }
    }
}

/// The whole milliseconds from `since` to `now`.
pub(in crate::controller) fn millis(now: Instant, since: Instant) -> u64 {
    let time = now.saturating_duration_since(since);
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}
