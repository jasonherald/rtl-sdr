//! What a cluster scan does, in the log. It hears several channels at once in
//! one window, and has as many windows as its channels need. The lines have
//! the names and fields of the sequential scanner's (`scanner/log.rs`) where
//! they mean the same, and `scan="cluster"` in each. Range Search has none
//! yet.
//!
//! - `scan started`, `scan stopped`: with the channels in the list, how many
//!   of them are locked out, the windows, and the `mode` of the squelch. With
//!   `off` the scan never stops on a channel. An edit of the list or of a
//!   setting ends the scan and starts a new one, both with that `reason`. A
//!   dragged slider does so with each step, and then only one edit in a
//!   second has the two lines. The last one gets them after the burst, so the
//!   lines just before can be of the new scan already. If the scan ends in
//!   the burst, its `scan stopped` is enough.
//! - `scan not started`: the receiver or the list does not allow it. After an
//!   edit this, `nothing to scan` or `hop failed` stands in place of `scan
//!   started`. With `plan_rejected` the sequential scanner takes the list of
//!   the panel.
//! - `nothing to scan`: the list is empty, or all of it is locked out.
//! - `visit`: one line for each window, written when the scan leaves it. A
//!   scan with one window never leaves it, so its only visit ends with the
//!   scan. Until then its `state` lines tell what it does. A visit that an
//!   edit without lines cuts short has none either.
//! - `state`: at once when a channel is confirmed (`listening`), hangs
//!   (`hanging`) or is given up (`searching`), also if it was never
//!   confirmed. A switch to another channel of the window is the `searching`
//!   of the one and the `listening` of the other. The start of a check has a
//!   line only if it mutes a call (`checking`). That call waits. It is then
//!   `listening` again (`returned`), or has a `searching` of its own.
//! - `hop failed`: at once. It ends the scan. The window was not heard, so it
//!   has no visit. If it is the first one, the scan has not started.
//! - `rotation`: one line for each pass through the windows, without the one
//!   that an edit cuts short.
//!
//! What the values are:
//!
//! - `span_hz` is how wide a window can be: the receiver's rate without the
//!   guards at its edges, whatever the mode was before the scan. Where it was
//!   measured, that is what the receiver passes evenly (`even_span.rs`).
//!   Elsewhere the filter of the tuner can already fall off at the edges, so
//!   a call there can measure lower than one in the middle.
//! - `center_hz` is the center of a window, `freq_hz` a channel in it.
//! - `visit_ms` and `rotation_ms` are times of the clock, and have the tune
//!   in them. There is no pause to leave out: without a source there is no
//!   cluster scan.
//! - `channels` of a visit are those in the window, all of them watched in
//!   the spectrum. `stops` counts the calls that were heard, so one visit can
//!   have several, and that of a rotation is their sum. `failed_checks`
//!   counts the carriers that did not become a stop.
//! - the `reason` of a visit is that of the last channel if the window was
//!   left at once for it, and `dwell_over` if there was none.
//! - `measured_db`, `threshold_db` and `noise_floor_db` are those of the
//!   channel in the line, from the block that made the change. They are not
//!   there if the block had no samples of that channel yet.
//! - `suppressed` is as for the sequential scanner. In a `scan started` it
//!   is the number of edits without lines.

use std::time::Instant;

use sdr_scanner::cluster::{ClusterBlock, ClusterRotation, PathChange, PathState};
use sdr_scanner::{ChangeReason, Pick};
use sdr_types::diag::{self, hundredths};

use crate::controller::health::Channel;
use crate::controller::scanner::log::shared::millis;
use crate::controller::scanner::log::{SWITCHED_OFF, StopReason};
use crate::controller::{DspState, UiToDsp, bias};

mod restart;
pub(in crate::controller) use restart::Restart;
use restart::{End, Limits};
pub(super) use restart::{not_started, nothing_to_scan};

/// The `scan` of each line, as in a health line.
const SCAN: &str = "cluster";

pub(in crate::controller) const ENABLED: StopReason = "enabled";
/// By the user, to a frequency.
pub(super) const TUNED: StopReason = "tuned";
/// A satellite pass or a WEFAX station was to take the receiver, and its
/// tune failed.
pub(super) const LIVE_TUNE_FAILED: StopReason = "live_tune_failed";
pub(super) const IQ_GAP: StopReason = "iq_gap";
pub(super) const FRONTEND_FAILED: StopReason = "frontend_failed";
pub(super) const RECEIVE_FAILED: StopReason = "receive_failed";
/// The panel or the engine's client no longer listens.
pub(super) const CLIENT_GONE: StopReason = "client_gone";
/// An edit could not tune back to the manual center, which ends the source.
pub(super) const RESTORE_FAILED: StopReason = "restore_failed";
pub(super) const PLAN_REJECTED: StopReason = "plan_rejected";

/// Why a command ends the scan. `edit` says that the scan starts again with
/// what the command changes.
pub(super) fn ended_by(cmd: &UiToDsp, edit: bool) -> StopReason {
    match cmd {
        UiToDsp::SetScannerEnabled(false) => SWITCHED_OFF,
        UiToDsp::Tune { .. } => TUNED,
        UiToDsp::UpdateScannerChannels(_) => ChangeReason::ChannelsChanged.name(),
        UiToDsp::LockoutScannerChannel(_) => ChangeReason::LockedOut.name(),
        UiToDsp::UnlockScannerChannel(_) => ChangeReason::Unlocked.name(),
        _ if edit => "setting_changed",
        _ => "other_command",
    }
}

/// What is known of the scan for the next lines. Empty while nobody listens.
pub(super) struct Log {
    /// When the hop to the next window started.
    hop: Option<Instant>,
    visit: Option<Visit>,
    limits: Limits,
    /// The scan before, if an edit has ended it for this one to start.
    edited: Option<End>,
    /// Why the window is left, if it was for its last channel.
    gave_up: Option<ChangeReason>,
    /// What went wrong in the scan itself, and ends it.
    cause: Option<StopReason>,
}

struct Visit {
    center_hz: u64,
    since: Instant,
    pick: Pick,
    channels: usize,
    stops: u32,
    failed_checks: u32,
}

impl Log {
    const fn empty() -> Self {
        Self {
            hop: None,
            visit: None,
            limits: Limits::new(),
            edited: None,
            gave_up: None,
            cause: None,
        }
    }

    /// The time for the next line, if somebody listens. Otherwise this clears
    /// the log: what it knows would be wrong by the time that somebody does.
    fn time_or_clear(&mut self, state: &DspState) -> Option<Instant> {
        if is_on() {
            return Some((state.clock)());
        }
        *self = Self::empty();
        None
    }

    /// Call once the window of `rotation` is tuned.
    pub(super) fn arrived(&mut self, rotation: &ClusterRotation) {
        let Some(since) = self.hop.take() else {
            return;
        };
        let pick = rotation.pick();
        self.limits.rotations.arrived(pick, since);
        self.visit = Some(Visit {
            center_hz: rotation.visit().2,
            since,
            pick,
            channels: rotation.watched(),
            stops: 0,
            failed_checks: 0,
        });
    }

    /// Call with each interval of the receiver.
    pub(super) fn heard(&mut self, state: &DspState, block: &ClusterBlock<'_>) {
        if block.selection.advance {
            // Only a channel that is given up leaves the path free.
            // The end of a call that waited comes before that of the path.
            self.gave_up = block.changes.last().map(|change| change.reason);
        }
        if block.changes.is_empty() {
            return;
        }
        let Some(now) = self.time_or_clear(state) else {
            return;
        };
        for change in block.changes {
            if let Some(visit) = &mut self.visit {
                visit.count(change);
            }
            if let Some((change, suppressed)) = self.limits.states.offer(*change, now) {
                write_state(&change, suppressed);
            }
        }
    }

    /// Call with each read. Writes what the limits have held back.
    pub(super) fn tick(&mut self, state: &DspState) {
        if self.limits.is_holding()
            && let Some(now) = self.time_or_clear(state)
        {
            self.limits.release(now);
        }
    }

    /// Call before the tune to the next window.
    pub(super) fn hop(&mut self, state: &DspState) {
        let reason = self.gave_up.take().unwrap_or(ChangeReason::DwellOver);
        if let Some(now) = self.time_or_clear(state) {
            if let Some(visit) = self.leave(reason.name(), now) {
                visit.write();
            }
            self.hop = Some(now);
        }
    }

    /// Call at once when the tune to the window of `rotation` fails.
    pub(super) fn hop_failed(&mut self, state: &DspState, rotation: &ClusterRotation) {
        self.write_end();
        // Losing the tune also stops the source.
        let reason = if bias::lost_told(state) {
            "unplugged"
        } else if state.running {
            "rejected"
        } else {
            "tune_lost"
        };
        self.cause = Some(reason);
        let center_hz = rotation.visit().2;
        tracing::debug!(target: diag::SCAN, scan = SCAN, center_hz, reason, "hop failed");
    }

    /// Nobody takes the scan's messages any more, which ends it.
    pub(super) fn client_gone(&mut self) {
        self.cause = Some(CLIENT_GONE);
    }

    /// End the visit.
    fn leave(&mut self, reason: &'static str, now: Instant) -> Option<VisitEnd> {
        self.limits.states.forget();
        let visit = self.visit.take()?;
        self.limits.rotations.left(visit.pick, visit.stops);
        Some(VisitEnd {
            visit_ms: millis(now, visit.since),
            visit,
            reason,
        })
    }
}

/// A visit that is over, with the values of that moment.
struct VisitEnd {
    visit: Visit,
    visit_ms: u64,
    reason: &'static str,
}

impl VisitEnd {
    fn write(&self) {
        let visit = &self.visit;
        tracing::debug!(
            target: diag::SCAN,
            scan = SCAN,
            center_hz = visit.center_hz,
            visit_ms = self.visit_ms,
            reason = self.reason,
            channels = visit.channels,
            stops = visit.stops,
            failed_checks = visit.failed_checks,
            priority_check = (visit.pick == Pick::PriorityCheck).then_some(true),
            "visit"
        );
    }
}

impl Visit {
    fn count(&mut self, change: &PathChange) {
        match change.to {
            // The same call goes on, or is over.
            _ if change.was_heard => {}
            PathState::Listening => self.stops += 1,
            PathState::Searching => self.failed_checks += 1,
            PathState::Checking | PathState::Hanging => {}
        }
    }
}

fn is_on() -> bool {
    tracing::enabled!(target: diag::SCAN, tracing::Level::DEBUG)
}

fn write_state(change: &PathChange, suppressed: u64) {
    let levels = change.gate.as_ref().map(Channel::levels);
    let levels = levels.unwrap_or_default();
    tracing::debug!(
        target: diag::SCAN,
        scan = SCAN,
        freq_hz = change.freq_hz,
        state = change.to.name(),
        reason = change.reason.name(),
        measured_db = levels.measured_db.map(hundredths),
        threshold_db = levels.threshold_db.map(hundredths),
        noise_floor_db = levels.noise_floor_db.map(hundredths),
        suppressed,
        "state"
    );
}
