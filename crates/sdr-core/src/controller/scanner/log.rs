//! What the sequential scanner does, in the log. The reasons come from the
//! scanner itself, as [`ChangeReason`].
//!
//! - `scan started`, `scan stopped`: with the channels in the list and how
//!   many of them are locked out. A scan also stops when no channel is left
//!   (`no_channel`), and starts again when there is one.
//! - `nothing to scan`: the scanner was switched on, and its list is empty or
//!   all of it is locked out. The scan starts once there is a channel.
//! - `scan list changed`: a new list came during a scan, with its counts. The
//!   rotation that it cuts short has no line.
//! - `scan paused`: the source has stopped or ended, and the scanner is still
//!   on. It goes on with the next block of samples.
//! - `visit`: one line for each channel, written when the scanner leaves it.
//! - `state`: at once when the scanner stops on a carrier (`listening`),
//!   starts to hang (`hanging`), hears a reply in the hang (`listening`
//!   again) or takes back a stop (`dwelling`). The change from `retuning` to
//!   `dwelling` on each quiet visit has no line: every visit has it.
//! - `hop failed`: at once. The visit is then spent on the channel before,
//!   muted, and its line has the reason `retune_failed`.
//! - `rotation`: one line for each pass through the list.
//! - `quiet levels emptied`: auto-squelch has to settle on each channel
//!   again. Without a line if there were none.
//!
//! What the values are:
//!
//! - `visit_ms` and `rotation_ms` are times of the clock. A visit starts when
//!   the hop does, so the tune is in it, and the visits of a rotation add up
//!   to it. The time without a source is in neither.
//! - `squelch` is how the squelch knew its threshold: `remembered` from an
//!   earlier visit, `settled` on this one, `unsettled` if it was left before
//!   that, `manual`, or `off`. If auto-squelch starts anew within a visit,
//!   the level from memory is gone, and it is `settled` or `unsettled`.
//! - `noise_floor_db` is the quiet level, as in a gate line.
//! - `gate_opened` says whether the power squelch found a carrier at any time
//!   of the visit, also where the tone or the voice did not follow.
//!   `stopped` is there if the scanner let it be heard.
//! - `priority_check` marks a visit that interrupts the rotation. A rotation
//!   counts all its `visits`, these too, and has their number.
//! - `measured_db`, `threshold_db` and `noise_floor_db` of a `state` line are
//!   those of the block that made the change.
//! - `suppressed` is the number of `state` lines, or of `rotation` lines,
//!   that were not written since the last one. A carrier can flicker with
//!   each block. Once such a burst is over, its last state gets its line. The
//!   rotations of a short list take less than a second, and then only one in
//!   a second has a line.

use std::time::Instant;

use sdr_scanner::{ChangeReason, Pick, ScannerCommand, ScannerState, SquelchState};
use sdr_types::diag::{self, RateLimit, hundredths};

use crate::controller::DspState;
use crate::controller::health::{Channel, whole};

/// The most `state` lines in one window of the limit.
pub(in crate::controller) const MAX_STATE_LINES: u32 = 5;

/// The same for `rotation` lines.
const MAX_ROTATION_LINES: u32 = 1;

/// The `reason` of a scan that the controller stopped.
pub(in crate::controller) type StopReason = &'static str;

/// By command: the user, or the UI before it tunes.
pub(in crate::controller) const SWITCHED_OFF: StopReason = "switched_off";
pub(in crate::controller) const RECORDING: StopReason = "recording";
/// A satellite pass or a WEFAX station took the receiver.
pub(in crate::controller) const LIVE_TUNE: StopReason = "live_tune";

/// What is known of the scan for the next lines. Empty while nobody listens.
pub(super) struct Log {
    visit: Option<Visit>,
    rotation: Option<Rotation>,
    states: RateLimit,
    rotations: RateLimit,
    /// Since when there is no source. The time of the log stands still.
    paused: Option<Instant>,
    /// The state that the scanner is in, if the limit took its line.
    unsaid: Option<Change>,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            visit: None,
            rotation: None,
            states: RateLimit::per_window(MAX_STATE_LINES),
            rotations: RateLimit::per_window(MAX_ROTATION_LINES),
            paused: None,
            unsaid: None,
        }
    }
}

struct Visit {
    freq_hz: u64,
    since: Instant,
    pick: Pick,
    start: Start,
    gate_opened: bool,
    stopped: bool,
}

/// How a visit started.
#[derive(Clone, Copy, PartialEq)]
enum Start {
    /// The receiver has not taken the tune, or not yet.
    NotTuned,
    /// Auto-squelch had a level from an earlier visit.
    LevelKnown,
    /// It had none, or has lost it since.
    LevelUnknown,
}

/// How the squelch knows its threshold.
enum Squelch {
    Remembered,
    Settled,
    Unsettled,
    /// Without auto-squelch: the name of the mode.
    Other(&'static str),
}

impl Squelch {
    fn name(&self) -> &'static str {
        match self {
            Self::Remembered => "remembered",
            Self::Settled => "settled",
            Self::Unsettled => "unsettled",
            Self::Other(name) => name,
        }
    }
}

/// What a `state` line says.
struct Change {
    to: ScannerState,
    reason: ChangeReason,
    /// The levels of the block that made the change.
    levels: Channel,
}

struct Rotation {
    since: Instant,
    visits: u32,
    priority_checks: u32,
    /// The visits with a stop on a carrier.
    stops: u32,
}

/// The time for the next line, if somebody listens. Otherwise this clears the
/// log: what it knows would be wrong by the time that somebody does.
fn time_or_clear(state: &mut DspState) -> Option<Instant> {
    if tracing::enabled!(target: diag::SCAN, tracing::Level::DEBUG) {
        return Some(state.scan.log.paused.unwrap_or_else(state.clock));
    }
    state.scan.log = Log::default();
    None
}

/// Call with the scanner's commands before any is applied: the gate still has
/// the channel that the scanner leaves.
pub(super) fn changes(state: &mut DspState, commands: &[ScannerCommand]) {
    if commands.is_empty() {
        return;
    }
    let Some(now) = time_or_clear(state) else {
        return;
    };
    let mut next_hz = None;
    for command in commands {
        match *command {
            ScannerCommand::Retune { freq_hz, .. } => next_hz = Some(freq_hz),
            ScannerCommand::StateChanged {
                state: to,
                reason,
                pick,
            } => match to {
                ScannerState::Retuning => {
                    if let Some(next) = next_hz.zip(pick) {
                        hop(state, next, reason, now);
                    }
                }
                ScannerState::Idle => rest(state, reason, now),
                ScannerState::Dwelling if reason == ChangeReason::Arrived => {}
                ScannerState::Dwelling | ScannerState::Listening | ScannerState::Hanging => {
                    stay(state, to, reason, now);
                }
            },
            _ => {}
        }
    }
}

/// The scanner goes on to another channel.
fn hop(state: &mut DspState, next: (u64, Pick), reason: ChangeReason, now: Instant) {
    leave(state, leave_reason(state, reason), now);
    if reason.starts_scan() {
        write_scan(state, "scan started", reason.name());
        if !state.running {
            state.scan.log.paused = Some(now);
        }
    }
    if reason == ChangeReason::ChannelsChanged {
        // The list starts over, so this was no full rotation.
        state.scan.log.rotation = None;
    }
    let (freq_hz, pick) = next;
    arrive(state, freq_hz, pick, now);
}

/// The scanner has no channel, or was switched off.
fn rest(state: &mut DspState, reason: ChangeReason, now: Instant) {
    leave(state, leave_reason(state, reason), now);
    state.scan.log.rotation = None;
    match reason {
        ChangeReason::Enabled => write_scan(state, "nothing to scan", reason.name()),
        // A scanner that had no channel has none yet, and `stop` has written
        // of a scan that was disabled.
        ChangeReason::Unlocked | ChangeReason::ChannelsAdded | ChangeReason::Disabled => {}
        _ => write_scan(state, "scan stopped", "no_channel"),
    }
}

/// Call with a new list, before the commands that it leads to. `was` is the
/// state from before. A scan that starts or ends with the list has its own
/// line.
pub(super) fn list_changed(state: &mut DspState, was: ScannerState) {
    let idle = [was, state.scan.scanner.state()].contains(&ScannerState::Idle);
    if idle || time_or_clear(state).is_none() {
        return;
    }
    state.scan.log.rotation = None;
    write_scan(state, "scan list changed", "channels_changed");
}

/// Call when the source closes, for whatever reason.
pub(in crate::controller) fn source_stopped(state: &mut DspState) {
    let scanning = state.scan.scanner.state() != ScannerState::Idle;
    if !scanning || state.scan.log.paused.is_some() {
        return;
    }
    if let Some(now) = time_or_clear(state) {
        state.scan.log.paused = Some(now);
        write_scan(state, "scan paused", "source_stopped");
    }
}

/// There are samples again. Move the start times past the pause.
fn resume(state: &mut DspState, paused: Instant) {
    let pause = (state.clock)().saturating_duration_since(paused);
    let log = &mut state.scan.log;
    log.paused = None;
    if let Some(visit) = &mut log.visit {
        visit.since += pause;
    }
    if let Some(rotation) = &mut log.rotation {
        rotation.since += pause;
    }
}

/// Call before the scanner is switched off.
pub(super) fn stop(state: &mut DspState, reason: StopReason) {
    if state.scan.scanner.state() == ScannerState::Idle {
        return;
    }
    let Some(now) = time_or_clear(state) else {
        return;
    };
    leave(state, reason, now);
    write_scan(state, "scan stopped", reason);
    state.scan.log = Log::default();
}

/// Call once a hop has tuned its channel and the gate is set up for it.
pub(super) fn tuned(state: &mut DspState) {
    if let Some(visit) = &mut state.scan.log.visit {
        let gate = state.radio.if_chain();
        // A hop re-arms the gate, so only a level from before makes it ready.
        let known = gate.auto_squelch_enabled() && gate.squelch_ready();
        visit.start = if known {
            Start::LevelKnown
        } else {
            Start::LevelUnknown
        };
    }
}

/// Call at once when a hop fails. It costs the channel, or ends the scan.
pub(super) fn hop_failed(freq_hz: u64, reason: StopReason) {
    tracing::debug!(target: diag::SCAN, freq_hz, reason, "hop failed");
}

/// Call with each new state of the gates that the scanner is told.
pub(super) fn gates(state: &mut DspState, squelch: SquelchState) {
    use SquelchState::{Open, PendingTone, PendingVoice};
    if let Some(visit) = &mut state.scan.log.visit {
        visit.gate_opened |= matches!(squelch, Open | PendingTone | PendingVoice);
    }
}

/// Call with each block. Writes the state that the limit has held back.
pub(super) fn tick(state: &mut DspState) {
    if let Some(paused) = state.scan.log.paused {
        resume(state, paused);
    }
    if let Some(visit) = &mut state.scan.log.visit
        && visit.start == Start::LevelKnown
        && !state.radio.if_chain().squelch_ready()
    {
        // Auto-squelch was started anew. What it has next is from this visit.
        visit.start = Start::LevelUnknown;
    }
    if state.scan.log.unsaid.is_none() {
        return;
    }
    let Some(now) = time_or_clear(state) else {
        return;
    };
    let log = &mut state.scan.log;
    if !log.states.is_over(now) {
        return;
    }
    if let Some(change) = log.unsaid.take()
        && let Some(suppressed) = log.states.admit(now)
    {
        // This one is written after all.
        write_state(state, &change, suppressed.saturating_sub(1));
    }
}

/// Call before the levels are emptied. `reason` is asked only for a line.
pub(super) fn levels_emptied(
    state: &DspState,
    levels: usize,
    freq_hz: Option<u64>,
    reason: impl FnOnce() -> Emptied,
) {
    if levels == 0 || !tracing::enabled!(target: diag::SCAN, tracing::Level::DEBUG) {
        return;
    }
    let (reason, setting) = match reason() {
        Emptied::Setting(name) => ("setting_changed", name),
        Emptied::SourceOpened => ("source_opened", None),
        Emptied::Reconnected => ("reconnected", None),
        Emptied::BackgroundRose => ("background_rose", None),
    };
    tracing::debug!(
        target: diag::SCAN,
        reason,
        setting,
        freq_hz,
        levels,
        scanning = state.scan.scanner.is_enabled(),
        "quiet levels emptied"
    );
}

/// Why the remembered levels hold no more.
pub(in crate::controller) enum Emptied {
    /// The one that changed, if it is known.
    Setting(Option<&'static str>),
    SourceOpened,
    /// To an `rtl_tcp` server.
    Reconnected,
    /// On the channel that the line names.
    BackgroundRose,
}

/// A hop that failed has no dwell of its own that could be over.
fn leave_reason(state: &DspState, reason: ChangeReason) -> &'static str {
    match &state.scan.log.visit {
        Some(visit) if visit.start == Start::NotTuned && reason == ChangeReason::DwellOver => {
            "retune_failed"
        }
        _ => reason.name(),
    }
}

/// End the visit, with its line.
fn leave(state: &mut DspState, reason: &'static str, now: Instant) {
    let log = &mut state.scan.log;
    log.unsaid = None;
    let Some(visit) = log.visit.take() else {
        return;
    };
    let priority_check = visit.pick == Pick::PriorityCheck;
    if let Some(rotation) = &mut log.rotation {
        rotation.visits += 1;
        rotation.priority_checks += u32::from(priority_check);
        rotation.stops += u32::from(visit.stopped);
    }
    // After a failed hop, the gate is still that of the channel before.
    let tuned = visit.start != Start::NotTuned;
    let squelch = tuned.then(|| squelch_of(state, &visit));
    let noise_floor_db = match squelch {
        Some(Squelch::Remembered | Squelch::Settled) => Channel::of(state).noise_floor_db,
        _ => None,
    };
    tracing::debug!(
        target: diag::SCAN,
        freq_hz = visit.freq_hz,
        visit_ms = millis(now, visit.since),
        reason,
        squelch = squelch.as_ref().map(Squelch::name),
        noise_floor_db = noise_floor_db.map(hundredths),
        gate_opened = tuned.then_some(visit.gate_opened),
        stopped = visit.stopped.then_some(true),
        priority_check = priority_check.then_some(true),
        "visit"
    );
}

fn squelch_of(state: &DspState, visit: &Visit) -> Squelch {
    let gate = state.radio.if_chain();
    match gate.squelch_mode_name() {
        "auto" if !gate.squelch_ready() => Squelch::Unsettled,
        "auto" if visit.start == Start::LevelKnown => Squelch::Remembered,
        "auto" => Squelch::Settled,
        other => Squelch::Other(other),
    }
}

/// Start the visit of a hop, and the rotation if it is the first of one.
fn arrive(state: &mut DspState, freq_hz: u64, pick: Pick, now: Instant) {
    let log = &mut state.scan.log;
    if pick == Pick::NewRotation {
        let rotation = log.rotation.replace(Rotation {
            since: now,
            visits: 0,
            priority_checks: 0,
            stops: 0,
        });
        if let Some(rotation) = rotation
            && let Some(suppressed) = log.rotations.admit(now)
        {
            write_rotation(&rotation, now, suppressed);
        }
    }
    log.visit = Some(Visit {
        freq_hz,
        since: now,
        pick,
        start: Start::NotTuned,
        gate_opened: false,
        stopped: false,
    });
}

/// The state changes, and the channel does not.
fn stay(state: &mut DspState, to: ScannerState, reason: ChangeReason, now: Instant) {
    let change = Change {
        to,
        reason,
        levels: Channel::of(state),
    };
    let log = &mut state.scan.log;
    if let Some(visit) = &mut log.visit {
        visit.stopped |= to == ScannerState::Listening;
    }
    if let Some(suppressed) = log.states.admit(now) {
        log.unsaid = None;
        write_state(state, &change, suppressed);
    } else {
        log.unsaid = Some(change);
    }
}

fn write_state(state: &DspState, change: &Change, suppressed: u64) {
    let Change { to, reason, levels } = change;
    tracing::debug!(
        target: diag::SCAN,
        freq_hz = %whole(state.center_freq),
        state = match to {
            ScannerState::Idle => "idle",
            ScannerState::Retuning => "retuning",
            ScannerState::Dwelling => "dwelling",
            ScannerState::Listening => "listening",
            ScannerState::Hanging => "hanging",
        },
        reason = reason.name(),
        measured_db = levels.measured_db.map(hundredths),
        threshold_db = levels.threshold_db.map(hundredths),
        noise_floor_db = levels.noise_floor_db.map(hundredths),
        suppressed,
        "state"
    );
}

fn write_rotation(rotation: &Rotation, now: Instant, suppressed: u64) {
    tracing::debug!(
        target: diag::SCAN,
        rotation_ms = millis(now, rotation.since),
        visits = rotation.visits,
        priority_checks = rotation.priority_checks,
        stops = rotation.stops,
        suppressed,
        "rotation"
    );
}

fn write_scan(state: &DspState, message: &'static str, reason: &'static str) {
    let scan = &state.scan;
    let locked_out =
        |channel: &&sdr_scanner::ScannerChannel| scan.scanner.is_locked_out(&channel.key);
    tracing::debug!(
        target: diag::SCAN,
        scan = "sequential",
        reason,
        channels = scan.channels.len(),
        locked_out = scan.channels.iter().filter(locked_out).count(),
        "{message}"
    );
}

/// The whole milliseconds from `since` to `now`.
fn millis(now: Instant, since: Instant) -> u64 {
    let time = now.saturating_duration_since(since);
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}
