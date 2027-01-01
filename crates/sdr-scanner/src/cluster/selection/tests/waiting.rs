//! A call that waits for a check of another channel also has an end.
use super::reasons::{change, changes, with_call};
use super::*;

/// A call on channel 0, and a check of channel 1 that started at 100 ms.
fn interrupted() -> ClusterSelector {
    let mut s = with_call(selector(&[0, 1]).with_priority_interruption(true));
    frame(&mut s, 100, [true, true], Some(OPEN));
    assert_eq!(change(&mut s), Some((1, "checking", "priority_check")));
    s
}

const SILENT: GateReport = GateReport {
    audio_open: false,
    ..PRIORITY
};
const ENDED: GateReport = GateReport { index: 1, ..CLOSED };

#[test]
fn a_call_that_ends_during_a_check_says_so_before_the_check_does() {
    let mut s = interrupted();
    frame(&mut s, 110, [false, true], Some(SILENT));
    assert_eq!(change(&mut s), None, "within its hang");
    frame(&mut s, 160, [false, true], Some(SILENT));
    assert_eq!(change(&mut s), Some((0, "searching", "hang_over")));
    frame(&mut s, 850, [false, true], Some(SILENT));
    let failed = Some((1, "searching", "voice_not_confirmed"));
    assert_eq!(change(&mut s), failed);
}

#[test]
fn a_call_that_ends_with_the_check_is_told_as_well() {
    let mut s = interrupted();
    frame(&mut s, 110, [false, true], Some(SILENT));
    frame(&mut s, 850, [false, true], Some(SILENT));
    assert_eq!(
        changes(&mut s),
        [
            (0, "searching", "hang_over"),
            (1, "searching", "voice_not_confirmed"),
        ]
    );
}

#[test]
fn a_call_that_ends_while_the_other_is_heard_is_told() {
    let mut s = interrupted();
    frame(&mut s, 140, [true, true], Some(PRIORITY));
    assert_eq!(change(&mut s), Some((1, "listening", "opened")));
    frame(&mut s, 150, [false, true], Some(PRIORITY));
    assert_eq!(change(&mut s), None);
    frame(&mut s, 200, [false, true], Some(PRIORITY));
    assert_eq!(change(&mut s), Some((0, "searching", "hang_over")));
    // It is a new call when it comes back.
    frame(&mut s, 210, [true, true], Some(ENDED));
    assert_eq!(change(&mut s), Some((1, "hanging", "carrier_ended")));
    frame(&mut s, 260, [true, false], Some(ENDED));
    assert_eq!(change(&mut s), Some((1, "searching", "hang_over")));
    frame(&mut s, 300, [true, false], Some(OPEN));
    assert_eq!(change(&mut s), Some((0, "listening", "opened")));
}

/// The scan goes on while the call still hangs.
#[test]
fn a_call_that_the_scan_does_not_wait_for_is_told_with_the_end_of_the_other() {
    let mut s = interrupted();
    frame(&mut s, 140, [true, true], Some(PRIORITY));
    frame(&mut s, 150, [true, true], Some(ENDED));
    changes(&mut s);
    frame(&mut s, 190, [false, true], Some(ENDED));
    assert_eq!(change(&mut s), None);
    assert!(frame(&mut s, 200, [false, true], Some(ENDED)).advance);
    assert_eq!(
        changes(&mut s),
        [
            (0, "searching", "carrier_ended"),
            (1, "searching", "hang_over"),
        ]
    );
}

/// The check of the old channel fails, and that is the end of its call.
#[test]
fn a_call_that_does_not_come_back_has_one_end_and_was_heard() {
    for (candidate, gate, reason) in [
        (false, CLOSED, "carrier_ended"),
        (true, CLOSED, "squelch_closed"),
    ] {
        let mut s = interrupted();
        frame(&mut s, 850, [true, true], Some(SILENT));
        let checks = s.take_changes();
        assert!(!checks[0].was_heard, "the check found no call");
        frame(&mut s, 860, [candidate, true], Some(gate));
        assert_eq!(change(&mut s), None);
        frame(&mut s, 1_700, [candidate, true], Some(gate));
        let told = s.take_changes();
        let [end] = &told[..] else {
            unreachable!("{told:?}");
        };
        assert!(end.was_heard);
        let end = (end.index, end.to.name(), end.reason.name());
        assert_eq!(end, (0, "searching", reason));
    }
}

/// Only one call can wait, so a second one takes the place of the first.
#[test]
fn a_call_that_loses_its_place_to_a_second_one_is_told() {
    let mut s = selector(&[0, 1, 0]).with_priority_interruption(true);
    let third = GateReport { index: 2, ..OPEN };
    for (ms, candidates, gate) in [
        (10, [true, false, false], None),
        (50, [true, false, false], Some(OPEN)),
        (60, [true, true, false], Some(OPEN)),
        (100, [true, true, false], Some(PRIORITY)),
        (110, [true, false, false], Some(ENDED)),
        // The first call fades for a moment when the second one starts.
        (160, [false, false, true], Some(ENDED)),
        (200, [true, false, true], Some(third)),
        (210, [true, true, true], Some(third)),
    ] {
        frame(&mut s, ms, candidates, gate);
        s.take_changes();
    }
    frame(&mut s, 250, [true, true, true], Some(PRIORITY));
    assert_eq!(
        changes(&mut s),
        [
            (0, "searching", "priority_check"),
            (1, "listening", "opened"),
        ]
    );
}

/// The first line of a call is a stop, and its end is not a failed check.
#[test]
fn each_change_says_whether_the_channel_was_heard_before() {
    let mut s = selector(&[0]);
    frame(&mut s, 10, [true], None);
    let mut told = Vec::new();
    for (ms, gate) in [
        (50, OPEN),
        (60, CLOSED),
        (70, OPEN),
        (80, CLOSED),
        (130, CLOSED),
    ] {
        frame(&mut s, ms, [true], Some(gate));
        told.extend(s.take_changes().iter().map(|c| c.was_heard));
    }
    assert_eq!(told, [false, true, true, true, true]);
}

#[test]
fn a_call_before_a_reset_is_not_known_after_it() {
    let mut s = interrupted();
    s.reset();
    frame(&mut s, 10, [true, false], None);
    frame(&mut s, 50, [true, false], Some(OPEN));
    assert_eq!(change(&mut s), Some((0, "listening", "opened")));
}
