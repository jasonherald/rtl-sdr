//! What a cluster scan does, in the log. It hears several channels at once in
//! one window, and has as many windows as its channels need. The lines have
//! the names and fields of the sequential scanner's (`scanner/log.rs`) where
//! they mean the same, and `scan="cluster"` in each. Range Search has none
//! yet.
//!
//! - `scan started`, `scan stopped`: with the channels in the list, how many
//!   of them are locked out, the windows, and the `mode` of the squelch. With
//!   `off` the scan never stops on a channel. An edit of the list or of a
//!   setting ends the scan and starts a new one, both with that `reason`.
//! - `nothing to scan`: all channels of the list are locked out.
//! - `visit`: one line for each window, written when the scan leaves it. A
//!   scan with one window never leaves it, so its only visit ends with the
//!   scan. Until then its `state` lines tell what it does.
//! - `state`: at once when a channel is confirmed (`listening`), hangs
//!   (`hanging`) or is given up (`searching`), also if it was never
//!   confirmed. A switch to another channel of the window is the `searching`
//!   of the one and the `listening` of the other. The start of a check has a
//!   line only if it mutes a call (`checking`).
//! - `hop failed`: at once. It ends the scan. The window was not heard, so it
//!   has no visit. If it is the first one, the scan has not started.
//! - `rotation`: one line for each pass through the windows.
//!
//! What the values are:
//!
//! - `center_hz` is the center of a window, `freq_hz` a channel in it.
//! - `visit_ms` and `rotation_ms` are times of the clock, and have the tune
//!   in them. There is no pause to leave out: without a source there is no
//!   cluster scan.
//! - `channels` of a visit are those in the window, all of them watched in
//!   the spectrum. `failed_checks` counts the carriers that did not become a
//!   stop, and `stops` the channels that were heard, each time anew.
//! - the `reason` of a visit is that of the last channel if the window was
//!   left at once for it, and `dwell_over` if there was none.
//! - `measured_db`, `threshold_db` and `noise_floor_db` are those of the
//!   channel in the line, from the block that made the change. They are not
//!   there if the block had no samples of that channel yet.
//! - `suppressed` is as for the sequential scanner.

use std::time::Instant;

use sdr_scanner::cluster::{ClusterBlock, ClusterRotation, ClusterSquelch, PathChange, PathState};
use sdr_scanner::{ChangeReason, Pick};
use sdr_types::diag::{self, hundredths};

use crate::controller::health::Channel;
use crate::controller::scanner::log::shared::{Limited, Rotations, millis};
use crate::controller::scanner::log::{MAX_STATE_LINES, SWITCHED_OFF, StopReason, locked_out};
use crate::controller::{DspState, UiToDsp, bias};

/// The `scan` of each line, as in a health line.
const SCAN: &str = "cluster";

pub(in crate::controller) const ENABLED: StopReason = "enabled";
/// By the user, to a frequency.
pub(super) const TUNED: StopReason = "tuned";
/// A satellite pass was to take the receiver, and its tune failed.
pub(super) const LIVE_TUNE_FAILED: StopReason = "live_tune_failed";
pub(super) const IQ_GAP: StopReason = "iq_gap";
pub(super) const FRONTEND_FAILED: StopReason = "frontend_failed";
pub(super) const RECEIVE_FAILED: StopReason = "receive_failed";
/// The panel or the engine's client no longer listens.
pub(super) const CLIENT_GONE: StopReason = "client_gone";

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
    rotations: Rotations,
    states: Limited<PathChange>,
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
    /// Call before the tune to the first window, which is part of its visit.
    pub(super) fn new(state: &DspState) -> Self {
        let mut log = Self::empty();
        log.hop = log.time_or_clear(state);
        log
    }

    const fn empty() -> Self {
        Self {
            hop: None,
            visit: None,
            rotations: Rotations::of(Some(SCAN)),
            states: Limited::per_window(MAX_STATE_LINES),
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

    /// Call once the first window is tuned and the scan has the receiver.
    pub(super) fn started(
        &mut self,
        state: &DspState,
        rotation: &ClusterRotation,
        panel: bool,
        reason: StopReason,
    ) {
        write_scan(state, rotation, panel, "scan started", reason);
        self.arrived(rotation);
    }

    /// Call once the window of `rotation` is tuned.
    pub(super) fn arrived(&mut self, rotation: &ClusterRotation) {
        let Some(since) = self.hop.take() else {
            return;
        };
        let pick = rotation.pick();
        self.rotations.arrived(pick, since);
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
            self.gave_up = block.change.map(|change| change.reason);
        }
        let Some(change) = block.change else {
            return;
        };
        let Some(now) = self.time_or_clear(state) else {
            return;
        };
        if let Some(visit) = &mut self.visit {
            visit.count(&change);
        }
        if let Some((change, suppressed)) = self.states.offer(change, now) {
            write_state(&change, suppressed);
        }
    }

    /// Call with each read. Writes the state that the limit has held back.
    pub(super) fn tick(&mut self, state: &DspState) {
        if self.states.is_holding()
            && let Some(now) = self.time_or_clear(state)
            && let Some((change, suppressed)) = self.states.release(now)
        {
            write_state(&change, suppressed);
        }
    }

    /// Call before the tune to the next window.
    pub(super) fn hop(&mut self, state: &DspState) {
        let reason = self.gave_up.take().unwrap_or(ChangeReason::DwellOver);
        if let Some(now) = self.time_or_clear(state) {
            self.leave(reason.name(), now);
            self.hop = Some(now);
        }
    }

    /// Call at once when the tune to the window of `rotation` fails.
    pub(super) fn hop_failed(&mut self, state: &DspState, rotation: &ClusterRotation) {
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

    /// Call before the receiver is tuned back. `reason` is what the
    /// controller knows, if the scan itself has no cause.
    pub(super) fn stop(
        &mut self,
        state: &DspState,
        rotation: &ClusterRotation,
        panel: bool,
        reason: StopReason,
    ) {
        let reason = self.cause.take().unwrap_or(reason);
        if let Some(now) = self.time_or_clear(state) {
            self.leave(reason, now);
            write_scan(state, rotation, panel, "scan stopped", reason);
        }
    }

    /// End the visit, with its line.
    fn leave(&mut self, reason: &'static str, now: Instant) {
        self.states.forget();
        let Some(visit) = self.visit.take() else {
            return;
        };
        self.rotations.left(visit.pick, visit.stops > 0);
        tracing::debug!(
            target: diag::SCAN,
            scan = SCAN,
            center_hz = visit.center_hz,
            visit_ms = millis(now, visit.since),
            reason,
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
        match (change.to, change.reason) {
            // The same call goes on.
            (PathState::Listening, ChangeReason::Reply | ChangeReason::Returned)
            | (PathState::Searching, ChangeReason::HangOver)
            | (PathState::Checking | PathState::Hanging, _) => {}
            (PathState::Listening, _) => self.stops += 1,
            (PathState::Searching, _) => self.failed_checks += 1,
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

/// `panel` says that the channels come from the scanner's list, which also
/// has those that are locked out.
fn write_scan(
    state: &DspState,
    rotation: &ClusterRotation,
    panel: bool,
    message: &'static str,
    reason: StopReason,
) {
    if !is_on() {
        return;
    }
    let locked_out = if panel { locked_out(state) } else { 0 };
    tracing::debug!(
        target: diag::SCAN,
        scan = SCAN,
        reason,
        channels = rotation.channels() + locked_out,
        locked_out,
        windows = rotation.visit().1,
        mode = match rotation.squelch() {
            ClusterSquelch::Disabled => "off",
            ClusterSquelch::Manual(_) => "manual",
            ClusterSquelch::Auto => "auto",
        },
        "{message}"
    );
}

/// The list of the panel has no channel that is not locked out.
pub(super) fn nothing_to_scan(state: &DspState, reason: StopReason) {
    tracing::debug!(
        target: diag::SCAN,
        scan = SCAN,
        reason,
        channels = state.scan.channels.len(),
        locked_out = locked_out(state),
        "nothing to scan"
    );
}
