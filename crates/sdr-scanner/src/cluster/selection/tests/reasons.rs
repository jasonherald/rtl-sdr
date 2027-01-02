//! Every change of the path has its reason, and no other interval has one.
use super::*;

/// The change of the last frame: the channel, the new state and the reason.
pub(super) fn change(s: &mut ClusterSelector) -> Option<Told> {
    let told = changes(s);
    assert!(told.len() < 2, "{told:?}");
    told.first().copied()
}

pub(super) type Told = (usize, &'static str, &'static str);

pub(super) fn changes(s: &mut ClusterSelector) -> Vec<Told> {
    let told = s.take_changes();
    assert!(s.take_changes().is_empty(), "told once");
    let told = told.iter();
    told.map(|c| (c.index, c.to.name(), c.reason.name()))
        .collect()
}

/// A selector with a call on channel 0, which hangs for 50 ms.
pub(super) fn with_call(mut s: ClusterSelector) -> ClusterSelector {
    frame(&mut s, 10, [true, false], None);
    assert_eq!(change(&mut s), None, "the start of a check is not told");
    frame(&mut s, 50, [true, false], Some(OPEN));
    assert_eq!(change(&mut s), Some((0, "listening", "opened")));
    s
}

#[test]
fn a_call_is_told_from_its_start_over_a_reply_to_its_end() {
    let mut s = with_call(selector(&[0, 0]));
    for (ms, gate, expected) in [
        (60, OPEN, None),
        (70, CLOSED, Some((0, "hanging", "carrier_ended"))),
        (80, CLOSED, None),
        (90, OPEN, Some((0, "listening", "reply"))),
        (100, CLOSED, Some((0, "hanging", "carrier_ended"))),
        (150, CLOSED, Some((0, "searching", "hang_over"))),
    ] {
        frame(&mut s, ms, [false, false], Some(gate));
        assert_eq!(change(&mut s), expected, "{ms}");
    }
}

#[test]
fn a_hang_says_what_was_lost() {
    let no_tone = GateReport {
        tone_pending: true,
        audio_open: false,
        ..OPEN
    };
    let no_voice = GateReport {
        audio_open: false,
        ..OPEN
    };
    let restarted = GateReport {
        carrier: Carrier::Calibrating,
        ..OPEN
    };
    for (gate, reason) in [
        (no_tone, "tone_lost"),
        (no_voice, "voice_lost"),
        (restarted, "squelch_restarted"),
    ] {
        let mut s = with_call(selector(&[0, 0]));
        frame(&mut s, 60, [true, false], Some(gate));
        assert_eq!(change(&mut s), Some((0, "hanging", reason)));
    }
}

#[test]
fn a_check_that_fails_says_what_was_missing() {
    const DEADLINE: u64 = 1_000;
    let calibrating = GateReport {
        carrier: Carrier::Calibrating,
        ..OPEN
    };
    let no_tone = GateReport {
        tone_pending: true,
        audio_open: false,
        ..OPEN
    };
    let no_voice = GateReport {
        audio_open: false,
        ..OPEN
    };
    for (carrier, gate, reason) in [
        (false, Some(OPEN), "carrier_ended"),
        (true, Some(calibrating), "not_settled"),
        (true, Some(CLOSED), "squelch_closed"),
        (true, Some(no_tone), "tone_not_confirmed"),
        (true, Some(no_voice), "voice_not_confirmed"),
        (true, None, "not_confirmed"),
    ] {
        let mut s = selector(&[0]);
        frame(&mut s, 10, [true], None);
        frame(&mut s, DEADLINE, [carrier], gate);
        assert_eq!(change(&mut s), Some((0, "searching", reason)));
    }
}

#[test]
fn a_priority_check_is_told_at_its_start_and_the_call_when_it_returns() {
    let mut s = with_call(selector(&[0, 1]).with_priority_interruption(true));
    let both = [true, true];
    frame(&mut s, 100, both, Some(OPEN));
    assert_eq!(change(&mut s), Some((1, "checking", "priority_check")));
    let blocked = GateReport {
        audio_open: false,
        ..PRIORITY
    };
    frame(&mut s, 850, both, Some(blocked));
    let failed = Some((1, "searching", "voice_not_confirmed"));
    assert_eq!(change(&mut s), failed);
    frame(&mut s, 900, both, Some(OPEN));
    assert_eq!(change(&mut s), Some((0, "listening", "returned")));
}

/// The channel with priority had a call of its own in between.
#[test]
fn an_interrupted_call_that_goes_on_after_the_other_returns() {
    let mut s = with_call(selector(&[0, 1]).with_priority_interruption(true));
    let both = [true, true];
    let closed = GateReport { index: 1, ..CLOSED };
    for (ms, gate, expected) in [
        (100, OPEN, (1, "checking", "priority_check")),
        (140, PRIORITY, (1, "listening", "opened")),
        (150, closed, (1, "hanging", "carrier_ended")),
        (200, closed, (1, "searching", "hang_over")),
        (240, OPEN, (0, "listening", "returned")),
    ] {
        frame(&mut s, ms, both, Some(gate));
        assert_eq!(change(&mut s), Some(expected), "{ms}");
    }
}

/// Nothing of the reply was heard, so it is not told.
#[test]
fn a_reply_that_is_interrupted_at_once_is_told_as_the_interruption() {
    let mut s = with_call(selector(&[0, 1]).with_priority_interruption(true));
    frame(&mut s, 60, [false, false], Some(CLOSED));
    assert_eq!(change(&mut s), Some((0, "hanging", "carrier_ended")));
    frame(&mut s, 70, [true, true], Some(OPEN));
    assert_eq!(change(&mut s), Some((1, "checking", "priority_check")));
}

#[test]
fn a_call_that_is_confirmed_by_its_onset_is_told_once() {
    let mut s = selector(&[0]);
    frame(&mut s, 10, [true], None);
    frame(&mut s, 50, [true], None);
    assert!(s.verify_onset(0, OPEN, false).is_some());
    assert_eq!(change(&mut s), None, "not confirmed yet");
    assert!(s.verify_onset(0, OPEN, true).is_some());
    assert_eq!(change(&mut s), Some((0, "listening", "opened")));
}

/// Only a Range Search holds a channel. Each call on it is one of its own.
#[test]
fn a_held_channel_is_told_after_the_hang_and_its_next_call_is_a_new_one() {
    let mut s = with_call(selector(&[0, 0]));
    s.set_pin(true);
    for (ms, gate, expected) in [
        (60, CLOSED, Some((0, "hanging", "carrier_ended"))),
        (110, CLOSED, Some((0, "held", "hang_over"))),
        (500, CLOSED, None),
    ] {
        frame(&mut s, ms, [false, false], Some(gate));
        assert_eq!(change(&mut s), expected, "{ms}");
    }
    frame(&mut s, 510, [true, false], Some(OPEN));
    let told = s.take_changes();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].to.name(), "listening");
    assert_eq!(told[0].reason.name(), "opened");
    assert!(!told[0].was_heard);
}

/// The command is the end of the call, so the next one does not return.
#[test]
fn a_call_after_a_skip_is_a_new_one() {
    let mut s = with_call(selector(&[0, 0]));
    s.skip();
    assert_eq!(change(&mut s), None);
    // The directed order of a search would leave the channel out.
    s.sweep_from = None;
    frame(&mut s, 400, [false, false], None);
    frame(&mut s, 410, [true, false], None);
    frame(&mut s, 450, [true, false], Some(OPEN));
    assert_eq!(change(&mut s), Some((0, "listening", "opened")));
}
