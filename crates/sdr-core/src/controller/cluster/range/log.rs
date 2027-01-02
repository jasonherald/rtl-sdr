//! What a Range Search does, in the log. The lines have the names and fields
//! of a cluster scan's (`cluster/log.rs`) where they mean the same, and
//! `scan="range_search"` in each, as in a health line.
//!
//! - `scan started`, `scan stopped`: with the range, its steps and the times
//!   that the user has set, the points in it (`channels`), how many of them
//!   are locked out, the windows, and the `mode` of the squelch. The receive
//!   mode is always NFM. A search does not start again by itself: an edit of
//!   a setting ends it (`other_command`).
//! - `scan not started`: the receiver or the request does not allow it. If
//!   the tune to the first window fails, `hop failed` stands in its place.
//! - `nothing to scan`: every point of the range is locked out.
//! - `scan list changed`: the user has locked out a point, and the windows
//!   are planned anew. If it was the last point, the scan stops.
//! - `command`: what the user does to a call: `hold`, `resume`, `skip` or
//!   `lockout`. It is `ignored` if that call was over by then, or if it does
//!   not fit. A `stop` has this line only if it is ignored, as one for an
//!   earlier search is.
//! - `visit`, `state`, `hop failed`: as in a cluster scan. A hold is the
//!   pause of a search: the scan stays on the channel when the hang is over
//!   (`held`), and each new call there is `listening` with the reason
//!   `opened`. A search with one window has one visit, which ends with the
//!   scan or with a lockout.
//! - `find`: one line for each call, when it is over. These are the calls
//!   that the panel keeps. A carrier that is rejected has no such line: it is
//!   the `searching` of a channel that was not `listening`, and is counted in
//!   the `failed_checks` of the visit.
//! - `rotation`: one line for each sweep, which is a pass through all
//!   windows. There is none for the sweep that a lockout cuts short, nor in a
//!   search with one window.
//!
//! What the values are:
//!
//! - `span_hz` is how wide a window can be, with the decimation of the manual
//!   mode, which a search keeps.
//! - the `reason` of a find is `hang_over`, or what has ended the call before
//!   that: `skipped`, `resumed` or `locked_out` by the user, or the reason of
//!   the stop. A resume ends a call only in its hang. A call that the user
//!   has ended gets no `state` line for it.
//! - `heard_ms` is how long the call was heard, in time of the samples,
//!   without the hang. `peak_db` is its loudest interval, on the scale of
//!   `measured_db`.
//! - `known` marks a find on a channel that had one in this search before. It
//!   goes by the lines, so not by what came while debug was off.
//! - `suppressed` is as for the cluster scan. No other line of a search has a
//!   limit: a call lasts at least as long as the shortest hang, unless the
//!   user ends it.

use std::collections::BTreeSet;

use sdr_scanner::cluster::ClusterBlock;
use sdr_scanner::range::sweep::{Command, Update};
use sdr_scanner::range::windows::ReceiverGeometry;
use sdr_scanner::range::{Direction, FrequencyGrid};
use sdr_scanner::{ChangeReason, Pick};
use sdr_types::diag::{self, hundredths};

use super::super::log::{
    CLIENT_GONE, ENABLED, Log, PLAN_REJECTED, RECEIVE_FAILED, Window, is_on, squelch_name,
    write_not_started,
};
use super::start::Refusal;
use super::{DspState, Output, Preflight, SWITCHED_OFF, Search};
use crate::controller::scanner::log::StopReason;
use crate::messages::RangeProgress;

/// The `scan` of each line.
const SCAN: &str = "range_search";

pub(super) const RECEIVER_CHANGED: StopReason = "receiver_changed";
pub(super) const REQUEST_EXPIRED: StopReason = "request_expired";
pub(super) const SQUELCH_OFF: StopReason = "squelch_off";

/// Why there is no plan for the receiver as it is.
pub(super) fn preflight_reason(error: &Preflight) -> StopReason {
    match error {
        Preflight::Unavailable => "no_receiver",
        Preflight::Rate => "rate_unverified",
        Preflight::DirectSampling => "direct_sampling",
        Preflight::Unverified => "source_unverified",
        Preflight::Limits => "tuner_limits",
        Preflight::Plan(_) | Preflight::Gap(_) => PLAN_REJECTED,
    }
}

pub(super) fn not_started(reason: StopReason) {
    write_not_started(SCAN, reason);
}

pub(super) fn nothing_to_scan(grid: FrequencyGrid, locked_out: usize) {
    tracing::debug!(
        target: diag::SCAN,
        scan = SCAN,
        reason = ENABLED,
        channels = grid.count(),
        locked_out,
        "nothing to scan"
    );
}

/// What is known of a search for the next lines.
pub(super) struct SearchLog {
    shared: Log,
    /// The channels that had a `find` line.
    known: BTreeSet<u64>,
    /// For the time of a number of samples.
    geometry: ReceiverGeometry,
}

impl SearchLog {
    /// Call before the tune to the first window.
    pub(super) fn new(state: &DspState, geometry: ReceiverGeometry) -> Self {
        Self {
            shared: Log::of(SCAN, state),
            known: BTreeSet::new(),
            geometry,
        }
    }

    /// Call with each read. Writes what the limit has held back.
    pub(super) fn tick(&mut self, state: &DspState) {
        self.shared.tick(state);
    }

    /// Call before the tune to the next window.
    pub(super) fn hop(&mut self, state: &DspState) {
        self.shared.hop(state);
    }

    /// Call at once when the tune to the window at `center_hz` fails.
    pub(super) fn hop_failed(&mut self, state: &DspState, center_hz: u64) -> StopReason {
        self.shared.hop_failed_at(state, center_hz)
    }

    /// The search cannot go on. Returns the text for the panel.
    pub(super) fn fail(&mut self, refusal: Refusal) -> String {
        self.shared.fail(refusal.reason);
        refusal.text
    }

    /// Call with each interval of the receiver, before the `output` has it.
    pub(super) fn heard(
        &mut self,
        state: &DspState,
        update: Update,
        block: &ClusterBlock<'_>,
        output: &Output,
    ) {
        self.shared.heard(state, block);
        if update.retired.is_some() {
            self.find(output.call(), ChangeReason::HangOver.name());
        }
    }

    /// Call when `call` is over, if there was one.
    fn find(&mut self, call: Option<RangeProgress>, reason: StopReason) {
        let Some(call) = call.filter(|_| is_on()) else {
            return;
        };
        let freq_hz = call.target.frequency_hz;
        let known = !self.known.insert(freq_hz);
        tracing::debug!(
            target: diag::SCAN,
            scan = SCAN,
            freq_hz,
            reason,
            heard_ms = millis(call.active_samples, self.geometry),
            peak_db = call.peak_if_dbfs.map(hundredths),
            known = known.then_some(true),
            "find"
        );
    }
}

/// The time of `samples` after the decimation.
fn millis(samples: u64, geometry: ReceiverGeometry) -> u64 {
    const MS_PER_SECOND: u64 = 1_000;
    let captured = samples.saturating_mul(u64::from(geometry.decimation));
    // A rate of zero is no receiver, and has no search.
    let rate_hz = u64::from(geometry.capture_rate_hz).max(1);
    captured.saturating_mul(MS_PER_SECOND) / rate_hz
}

/// How a line names `command`, its channel, and why it ends a call.
fn words(command: Command) -> (&'static str, Option<u64>, StopReason) {
    let hz = |target: sdr_scanner::range::sweep::Target| Some(target.frequency_hz);
    match command {
        // A hold ends no call.
        Command::Hold(target) => ("hold", hz(target), "held"),
        Command::Resume(target) => ("resume", hz(target), "resumed"),
        Command::Skip(target) => ("skip", hz(target), "skipped"),
        Command::Lockout(target) => ("lockout", hz(target), ChangeReason::LockedOut.name()),
        Command::Stop { .. } => ("stop", None, SWITCHED_OFF),
    }
}

impl Search {
    /// Call once the first window is tuned and the search has the receiver.
    pub(super) fn log_started(&self) {
        self.write_scan("scan started", ENABLED);
    }

    /// The first window was not tuned. A hop that failed has its own line.
    pub(super) fn log_refused(&self, reason: StopReason) {
        if !self.log.shared.has_failed() {
            not_started(self.or_client_gone(reason));
        }
    }

    /// Any message to a panel that is gone fails, whatever it was about.
    fn or_client_gone(&self, reason: StopReason) -> StopReason {
        if reason == RECEIVE_FAILED && self.output.check().is_err() {
            CLIENT_GONE
        } else {
            reason
        }
    }

    /// Call once the window of the visit is tuned.
    pub(super) fn log_arrived(&mut self) {
        let window = &self.plan.windows()[self.sweep.status().visit.window];
        self.log.shared.arrived_at(Window {
            center_hz: window.center_hz,
            pick: if self.sweep.starts_pass() {
                Pick::NewRotation
            } else {
                Pick::SameRotation
            },
            channels: window.channels_hz().len(),
        });
    }

    /// Call with each command of the user, and with what it has changed,
    /// before the call is taken from the output.
    pub(super) fn log_command(&mut self, command: Command, update: Option<Update>) {
        let (name, freq_hz, reason) = words(command);
        let stops = matches!(command, Command::Stop { .. });
        if !stops || update.is_none() {
            tracing::debug!(
                target: diag::SCAN,
                scan = SCAN,
                command = name,
                freq_hz,
                ignored = update.is_none().then_some(true),
                "command"
            );
        }
        let Some(update) = update else {
            return;
        };
        // Also if the call was over and the channel was only held.
        if update.status.target.is_none() {
            self.log.shared.path_taken();
        }
        if update.retired.is_some() {
            self.log.find(self.output.call(), reason);
        }
    }

    /// Call when a lockout has led to a new plan, before its first tune.
    pub(super) fn log_replanned(&mut self, state: &DspState) {
        let reason = ChangeReason::LockedOut;
        self.log.shared.cut_short(state, reason);
        self.write_scan("scan list changed", reason.name());
    }

    /// Call before the receiver is tuned back. `reason` is what the
    /// controller knows, if the search itself has no cause.
    pub(in crate::controller::cluster) fn log_stop(
        &mut self,
        state: &DspState,
        reason: StopReason,
    ) {
        let reason = self.log.shared.cause_or(reason);
        let reason = self.or_client_gone(reason);
        self.log.find(self.output.call(), reason);
        let Some(now) = self.log.shared.time_or_clear(state) else {
            return;
        };
        if let Some(visit) = self.log.shared.leave(reason, now) {
            visit.write();
        }
        self.write_scan("scan stopped", reason);
    }

    fn write_scan(&self, message: &'static str, reason: StopReason) {
        let settings = self.grid.settings();
        tracing::debug!(
            target: diag::SCAN,
            scan = SCAN,
            reason,
            lower_hz = settings.lower_hz,
            upper_hz = settings.upper_hz,
            spacing_hz = settings.spacing_hz,
            bandwidth_hz = settings.bandwidth_hz,
            direction = match settings.direction {
                Direction::Up => "up",
                Direction::Down => "down",
            },
            dwell_ms = settings.dwell_ms,
            hang_ms = settings.hang_ms,
            channels = self.grid.count(),
            locked_out = self.sweep.lockouts().len(),
            windows = self.plan.windows().len(),
            span_hz = self.plan.span_hz(),
            mode = squelch_name(self.config.squelch),
            "{message}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_of_a_call_counts_the_decimation() {
        let geometry = ReceiverGeometry {
            source_id: 0,
            min_tuner_hz: 0,
            max_tuner_hz: 0,
            converter_offset_hz: 0.0,
            capture_rate_hz: 2_400_000,
            decimation: 8,
        };
        assert_eq!(millis(300_000, geometry), 1_000);
    }
}
