//! What the lines of a Range Search cost.
use super::super::limits::{READS, counting_clock, flicker};
use super::*;
use crate::controller::scanner::log::MAX_STATE_LINES;

#[test]
fn no_time_is_read_for_a_line_of_a_search_when_debug_is_off() {
    let mut rig = rig();
    rig.state.clock = counting_clock;
    let started = NOW.get();
    capture("info", || {
        let _events = begin(&mut rig, 1, wide());
        rig.until_owned(Input::Lower, true);
        rig.until_owned(Input::Quiet, false);
        rig.blocks(Input::Quiet, 3 * QUIET_BLOCKS);
        stop(&mut rig, 1);
    });
    // The count of lost samples asks for the time with each block.
    let blocks = NOW.get().saturating_sub(started).as_millis() / BLOCK.as_millis();
    assert!(blocks > 0);
    assert_eq!(READS.get() as u128, blocks);
}

#[test]
fn a_log_that_is_switched_on_during_a_search_starts_with_the_next_visit() {
    let mut rig = rig();
    let mut events = None;
    logged(|| events = Some(begin(&mut rig, 1, wide())));
    capture("info", || rig.blocks(Input::Quiet, 2 * QUIET_BLOCKS));
    let lines = logged(|| rig.blocks(Input::Quiet, 2 * QUIET_BLOCKS));
    let times = told(&lines, &["visit_ms"]);
    assert_eq!(times, [format!("visit {QUIET_VISIT}")]);
}

/// A call whose start is no longer in the second of the limit.
fn on_long_call() -> (Running, Target) {
    let (mut search, target) = Running::on_call(pair(), Input::Upper);
    search.rig.blocks(Input::Upper, SECOND);
    (search, target)
}

#[test]
fn a_flickering_call_of_a_search_is_limited_and_ends_with_its_last_state() {
    const REPLIES: usize = 20;
    /// Past the second of the limit, and still in the hang.
    const WAIT: usize = 30;
    let (mut search, _) = on_long_call();
    let lines = logged(|| {
        flicker(&mut search.rig, REPLIES);
        search.rig.blocks(Input::Quiet, WAIT);
    });
    let text = told(&lines, &["state", "reason", "suppressed"]);
    let most = MAX_STATE_LINES as usize;
    assert_eq!(text.len(), most + 1, "{text:?}");
    // One of those held back is this line.
    let never = 2 * REPLIES + 1 - most - 1;
    assert_eq!(text[most], format!("state hanging carrier_ended {never}"));
}

/// Otherwise a call that the user has ended would hang a second later.
#[test]
fn a_state_that_was_held_back_is_dropped_when_the_user_ends_the_call() {
    for end in [Command::Skip, Command::Lockout] {
        let (mut search, target) = on_long_call();
        let lines = logged(|| {
            flicker(&mut search.rig, 10);
            search.command(end(target));
            search.rig.blocks(Input::Quiet, 2 * SECOND);
        });
        assert_eq!(only(lines, "state").len(), MAX_STATE_LINES as usize);
    }
}

/// There is no call to end, and still the channel is no longer held.
#[test]
fn a_held_line_that_was_kept_back_is_dropped_when_the_user_releases_the_channel() {
    for release in [Command::Skip, Command::Resume] {
        let (mut search, target) = on_long_call();
        let lines = logged(|| {
            search.command(Command::Hold(target));
            flicker(&mut search.rig, 10);
            search.silence();
            search.command(release(target));
            search.rig.blocks(Input::Quiet, 2 * SECOND);
        });
        let states = told(&only(lines, "state"), &["state"]);
        assert_eq!(states.len(), MAX_STATE_LINES as usize, "{states:?}");
    }
}

/// Two windows with the shortest dwell, and the most of all other lines. A
/// call has at least the shortest hang, so there are two finds in a second.
#[test]
fn an_hour_of_a_fast_search_stays_under_its_size() {
    const MS_PER_HOUR: usize = 3_600_000;
    const SECONDS_PER_HOUR: usize = 3_600;
    const FINDS_PER_SECOND: usize = 2;
    const MOST: usize = 12_600_000;
    let settings = RangeSettings {
        dwell_ms: sdr_scanner::DWELL_MIN_MS,
        ..wide()
    };
    let mut rig = rig();
    rig.command(UiToDsp::SetAutoSquelch(true));
    let lines = logged(|| {
        let _events = begin(&mut rig, 1, settings);
        rig.until_owned(Input::Lower, true);
        rig.until_owned(Input::Quiet, false);
        rig.blocks(Input::Quiet, 2 * SECOND);
    });
    let longest = |message| {
        let lines = only(lines.clone(), message);
        lines.iter().map(bytes).max().unwrap()
    };
    let limited = MAX_STATE_LINES as usize * longest("state")
        + longest("rotation")
        + FINDS_PER_SECOND * longest("find");
    let visits = MS_PER_HOUR / (sdr_scanner::SETTLE_MS + settings.dwell_ms) as usize;
    let per_hour = visits * longest("visit") + SECONDS_PER_HOUR * limited;
    assert!(per_hour < MOST, "{per_hour}");
    // The bound says something.
    assert!(per_hour > MOST / 10 * 8, "{per_hour}");
}
