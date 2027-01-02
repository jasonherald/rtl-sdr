//! What the lines of a cluster scan cost: nothing when nobody listens, and a
//! bounded size otherwise.
use super::*;
use crate::controller::scanner::log::MAX_STATE_LINES;

thread_local! {
    pub(super) static READS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn counting_clock() -> Instant {
    READS.set(READS.get() + 1);
    clock()
}

#[test]
fn no_time_is_read_for_a_line_when_debug_is_off() {
    let mut rig = rig();
    rig.state.clock = counting_clock;
    let started = NOW.get();
    capture("info", || {
        rig.bookmarks(list(2));
        rig.until_owned(Input::Upper, true);
        rig.until_owned(Input::Quiet, false);
        rig.blocks(Input::Quiet, 3 * QUIET_BLOCKS);
        rig.command(UiToDsp::SetScannerEnabled(false));
    });
    // The count of lost samples asks for the time with each block.
    let blocks = NOW.get().saturating_sub(started).as_millis() / BLOCK.as_millis();
    assert!(blocks > 0);
    assert_eq!(READS.get() as u128, blocks);
}

/// What was known when the lines were switched off is not true later.
#[test]
fn a_log_that_is_switched_on_during_a_scan_starts_with_the_next_visit() {
    let mut rig = rig();
    logged(|| rig.bookmarks(list(2)));
    capture("info", || rig.blocks(Input::Quiet, 2 * QUIET_BLOCKS));
    let lines = logged(|| rig.blocks(Input::Quiet, 2 * QUIET_BLOCKS));
    let expected = format!("visit {SECOND_CENTER} {QUIET_VISIT}");
    assert_eq!(told(&lines, &["center_hz", "visit_ms"]), [expected]);
}

/// A call that fades and comes back `replies` times, and then fades again.
pub(super) fn flicker(rig: &mut Rig, replies: usize) {
    for _ in 0..replies {
        rig.blocks(Input::Quiet, 2);
        rig.blocks(Input::Upper, 2);
    }
    rig.blocks(Input::Quiet, 2);
}

fn flickering(windows: i32, hang_ms: u32) -> Rig {
    let mut rig = rig();
    let mut channels = list(windows);
    channels[1].hang_ms = hang_ms;
    capture("info", || {
        rig.bookmarks(channels);
        rig.until_owned(Input::Upper, true);
    });
    rig
}

#[test]
fn a_flickering_carrier_is_limited_and_ends_with_its_last_state() {
    const REPLIES: usize = 20;
    let mut rig = flickering(1, sdr_scanner::HANG_MAX_MS);
    let lines = logged(|| {
        flicker(&mut rig, REPLIES);
        rig.blocks(Input::Quiet, SECOND);
    });
    let most = MAX_STATE_LINES as usize;
    let text = told(&lines, &["state", "reason", "suppressed"]);
    assert_eq!(text.len(), most + 1, "{text:?}");
    assert_eq!(text[0], "state hanging carrier_ended 0");
    // One of those held back is this line.
    let never = 2 * REPLIES + 1 - most - 1;
    assert_eq!(text[most], format!("state hanging carrier_ended {never}"));
    // Its level is that of the block that closed the gate, not of now.
    let levels = told(&lines, &["measured_db"]);
    assert_eq!(levels[most], levels[0]);
}

#[test]
fn a_state_that_was_held_back_is_dropped_with_its_visit() {
    let mut rig = flickering(2, HANG_MS);
    let lines = logged(|| {
        flicker(&mut rig, 10);
        // Through the hang to the next windows.
        rig.blocks(Input::Quiet, SECOND);
    });
    assert_eq!(only(lines, "state").len(), MAX_STATE_LINES as usize);
}

/// The rotations of two windows take about a quarter of a second.
#[test]
fn a_short_plan_gets_one_rotation_line_in_a_second() {
    const ROTATIONS: usize = 12;
    let mut rig = rig();
    let lines = logged(|| {
        rig.bookmarks(list(2));
        rig.blocks(Input::Quiet, 2 * ROTATIONS * QUIET_BLOCKS);
    });
    let suppressed = told(&only(lines, "rotation"), &["suppressed"]);
    assert_eq!(suppressed, ["rotation 0", "rotation 3", "rotation 3"]);
}

/// A scan that hops without a delay, with the most lines of states, rotations
/// and restarts that the limits let through. A quiet one has the visits alone.
#[test]
fn an_hour_of_a_fast_cluster_scan_stays_under_its_size() {
    const MS_PER_HOUR: usize = 3_600_000;
    const SECONDS_PER_HOUR: usize = 3_600;
    /// The dwell, and the bytes in an hour.
    const DEFAULT: (u32, usize) = (sdr_scanner::DEFAULT_DWELL_MS, 11_500_000);
    const SHORTEST: (u32, usize) = (sdr_scanner::DWELL_MIN_MS, 14_500_000);
    let mut rig = rig();
    rig.command(UiToDsp::SetAutoSquelch(true));
    let mut channels = list(2);
    channels[1].ctcss = Some(CtcssMode::Tone(123.0));
    let lines = logged(|| {
        rig.bookmarks(channels);
        rig.blocks(Input::Upper, MAX_BLOCKS);
        rig.blocks(Input::Quiet, MAX_BLOCKS);
        rig.command(UiToDsp::SetSquelch(-50.0));
        rig.command(UiToDsp::SetSquelch(-51.0));
        rig.blocks(Input::Quiet, SECOND + 1);
    });
    let longest = |message| {
        let lines = only(lines.clone(), message);
        lines.iter().map(bytes).max().unwrap()
    };
    // The end of the visit, of the scan, and the new start.
    let restart = longest("visit") + longest("scan stopped") + longest("scan started");
    let limited = MAX_STATE_LINES as usize * longest("state") + longest("rotation") + restart;
    for (dwell_ms, most) in [DEFAULT, SHORTEST] {
        let visits = MS_PER_HOUR / (sdr_scanner::SETTLE_MS + dwell_ms) as usize;
        let per_hour = visits * longest("visit") + SECONDS_PER_HOUR * limited;
        assert!(per_hour < most, "{dwell_ms} ms: {per_hour}");
        // The bound says something.
        assert!(per_hour > most / 10 * 8, "{dwell_ms} ms: {per_hour}");
    }
}
