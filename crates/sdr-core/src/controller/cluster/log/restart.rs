//! The start and the stop of a cluster scan in the log. An edit makes both,
//! and a slider that is dragged makes many edits. So the two lines of an edit
//! are one unit for the limit, and the limits outlive the scan. The lines
//! also wait for the command of the edit: only then is it known whether the
//! scan has started again.

use std::time::Instant;

use sdr_scanner::cluster::{ClusterRotation, PathChange};
use sdr_types::diag;

use super::{CLIENT_GONE, Log, SCAN, VisitEnd, squelch_name, write_state};
use crate::controller::DspState;
use crate::controller::scanner::log::shared::{Limited, Rotations};
use crate::controller::scanner::log::{MAX_STATE_LINES, StopReason, locked_out};

/// The most edits with lines in one window of the limit.
const MAX_RESTARTS: u32 = 1;

/// The lines with a limit. An edit hands them on to the next scan.
pub(super) struct Limits {
    /// The `scan` of each line.
    pub(super) scan: &'static str,
    pub(super) rotations: Rotations,
    pub(super) states: Limited<PathChange>,
    /// The stop and the start of each edit.
    restarts: Limited<(Scan, Scan)>,
}

impl Limits {
    pub(super) const fn of(scan: &'static str) -> Self {
        Self {
            scan,
            rotations: Rotations::of(Some(scan)),
            states: Limited::per_window(MAX_STATE_LINES),
            restarts: Limited::per_window(MAX_RESTARTS),
        }
    }

    /// Ask this before the time is read for [`Self::release`].
    pub(super) fn is_holding(&self) -> bool {
        self.restarts.is_holding() || self.states.is_holding()
    }

    /// Write what was held back, once its burst is over.
    pub(super) fn release(&mut self, now: Instant) {
        if let Some(((stopped, started), suppressed)) = self.restarts.release(now) {
            stopped.write("scan stopped", None);
            started.write("scan started", Some(suppressed));
        }
        if let Some((change, suppressed)) = self.states.release(now) {
            write_state(self.scan, &change, suppressed);
        }
    }
}

/// The values of a `scan started` or a `scan stopped` line.
struct Scan {
    reason: StopReason,
    channels: usize,
    locked_out: usize,
    windows: usize,
    span_hz: u32,
    mode: &'static str,
}

impl Scan {
    /// `panel` says that the channels come from the scanner's list, which
    /// also has those that are locked out.
    fn of(state: &DspState, rotation: &ClusterRotation, panel: bool, reason: StopReason) -> Self {
        let locked_out = if panel { locked_out(state) } else { 0 };
        Self {
            reason,
            channels: rotation.channels() + locked_out,
            locked_out,
            windows: rotation.visit().1,
            span_hz: rotation.span_hz(),
            mode: squelch_name(rotation.squelch()),
        }
    }

    fn write(&self, message: &'static str, suppressed: Option<u64>) {
        tracing::debug!(
            target: diag::SCAN,
            scan = SCAN,
            reason = self.reason,
            channels = self.channels,
            locked_out = self.locked_out,
            windows = self.windows,
            span_hz = self.span_hz,
            mode = self.mode,
            suppressed,
            "{message}"
        );
    }
}

/// The end of a scan, with its last visit.
pub(super) struct End {
    visit: Option<VisitEnd>,
    stopped: Scan,
}

impl End {
    fn write(&self) {
        if let Some(visit) = &self.visit {
            visit.write();
        }
        self.stopped.write("scan stopped", None);
    }
}

/// What an edit keeps of the scan that it has ended, until it is known
/// whether the scan starts again.
pub(in crate::controller) struct Restart {
    end: End,
    limits: Limits,
}

impl Log {
    /// Call before the tune to the first window, which is part of its visit.
    pub(in crate::controller::cluster) fn new(state: &mut DspState) -> Self {
        let mut log = Self::empty(SCAN);
        if let Some(restart) = state.scan.cluster_restart.take() {
            log.limits = restart.limits;
            log.edited = Some(restart.end);
        }
        log.hop = log.time_or_clear(state);
        log
    }

    /// Call once the first window is tuned and the scan has the receiver.
    pub(in crate::controller::cluster) fn started(
        &mut self,
        state: &DspState,
        rotation: &ClusterRotation,
        panel: bool,
        reason: StopReason,
    ) {
        let Some(now) = self.time_or_clear(state) else {
            return;
        };
        let started = Scan::of(state, rotation, panel, reason);
        if let Some(End { visit, stopped }) = self.edited.take() {
            let told = self.limits.restarts.offer((stopped, started), now);
            if let Some(((stopped, started), suppressed)) = told {
                End { visit, stopped }.write();
                started.write("scan started", Some(suppressed));
            }
        } else {
            started.write("scan started", None);
        }
        self.arrived(rotation);
    }

    /// Call before the receiver is tuned back. `reason` is what the
    /// controller knows, if the scan itself has no cause. With `edit` the
    /// scan is to start again, and its lines wait for that.
    pub(in crate::controller::cluster) fn stop(
        &mut self,
        state: &mut DspState,
        rotation: &ClusterRotation,
        panel: bool,
        reason: StopReason,
        edit: bool,
    ) {
        let reason = self.cause_or(reason);
        let Some(now) = self.time_or_clear(state) else {
            return;
        };
        let end = End {
            visit: self.leave(reason, now),
            stopped: Scan::of(state, rotation, panel, reason),
        };
        if edit {
            let mut limits = std::mem::replace(&mut self.limits, Limits::of(SCAN));
            limits.rotations.forget();
            state.scan.cluster_restart = Some(Restart { end, limits });
        } else {
            end.write();
        }
    }

    /// Nobody has taken the first messages of the scan.
    pub(in crate::controller::cluster) fn client_gone_at_start(&mut self, state: &mut DspState) {
        self.write_end();
        not_started(state, CLIENT_GONE);
    }

    /// The scan does not start, so the edit before has only ended one.
    pub(super) fn write_end(&mut self) {
        if let Some(end) = self.edited.take() {
            end.write();
        }
    }
}

/// An edit has ended the scan, and it does not start again. This is no part
/// of a burst, so no limit holds it back.
fn write_end(state: &mut DspState) {
    if let Some(restart) = state.scan.cluster_restart.take() {
        restart.end.write();
    }
}

/// The scan does not start, or not again after an edit.
pub(in crate::controller::cluster) fn not_started(state: &mut DspState, reason: StopReason) {
    write_end(state);
    write_not_started(SCAN, reason);
}

pub(in crate::controller::cluster) fn write_not_started(scan: &'static str, reason: StopReason) {
    tracing::debug!(target: diag::SCAN, scan, reason, "scan not started");
}

/// The list of the panel is empty, or all of it is locked out.
pub(in crate::controller::cluster) fn nothing_to_scan(state: &mut DspState, reason: StopReason) {
    write_end(state);
    tracing::debug!(
        target: diag::SCAN,
        scan = SCAN,
        reason,
        channels = state.scan.channels.len(),
        locked_out = locked_out(state),
        "nothing to scan"
    );
}
