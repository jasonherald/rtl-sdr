//! A channel with priority interrupts a call, and the call comes back.
use super::*;

#[test]
fn fresh_priority_cannot_release_audio_over_a_held_call() {
    let mut s = interrupt_normal();
    let held = frame(&mut s, 110, [true, true], Some(PRIORITY));
    assert_eq!(frame(&mut s, 140, [true, true], Some(PRIORITY)), held);
    assert_eq!(s.verify_onset(1, PRIORITY, true), None);
    assert_eq!(s.selection().owner, Some(0));
    assert_eq!(s.selection().audible, None);
}

#[test]
fn finish_current_call_by_default_and_never_interrupt_equal_priority() {
    for (first, interrupt) in [(0, false), (1, true)] {
        let mut s = selector(&[first, 9]).with_priority_interruption(interrupt);
        frame(&mut s, 10, [true, false], None);
        frame(&mut s, 50, [true, false], Some(OPEN));
        let choice = frame(&mut s, 1000, [true, true], Some(OPEN));
        assert_eq!(choice.selected, Some(0));
        assert_eq!(choice.audible, Some(0));
    }
}

fn interrupt_normal() -> ClusterSelector {
    let mut s = selector(&[0, 1]).with_priority_interruption(true);
    frame(&mut s, 10, [true, false], None);
    frame(&mut s, 50, [true, false], Some(OPEN));
    let probing = frame(&mut s, 100, [true, true], Some(OPEN));
    assert_eq!(probing.selected, Some(1));
    assert_eq!(probing.owner, Some(0));
    assert_eq!(probing.audible, None);
    s
}

#[test]
fn failed_priority_is_silent_and_revalidates_the_old_path_before_resuming() {
    let mut s = interrupt_normal();
    let both = [true, true];
    let blocked = GateReport {
        audio_open: false,
        ..PRIORITY
    };
    assert_eq!(frame(&mut s, 849, both, Some(blocked)).owner, Some(0));
    let returning = frame(&mut s, 850, both, Some(blocked));
    assert_eq!(returning.selected, Some(0));
    assert_eq!(returning.owner, Some(0));
    assert_eq!(returning.audible, None);
    assert_eq!(frame(&mut s, 860, both, Some(OPEN)), returning);
    assert_eq!(frame(&mut s, 979, both, Some(OPEN)), returning);
    // 750 ms failed verification plus 130 ms to revalidate an early carrier.
    assert_eq!(frame(&mut s, 980, both, Some(OPEN)).audible, Some(0));
    assert_eq!(frame(&mut s, 2000, both, Some(OPEN)).audible, Some(0));
    frame(&mut s, 2010, [true, false], Some(OPEN));
    assert_eq!(frame(&mut s, 2020, both, Some(OPEN)).selected, Some(1));
}

#[test]
fn failed_interruption_cannot_resurrect_an_ended_call_or_reuse_its_gates() {
    let mut s = interrupt_normal();
    let holding = frame(&mut s, 110, [false, true], None);
    assert_eq!(holding.owner, Some(0));
    assert_eq!(frame(&mut s, 160, [false, true], None).owner, None);
    let rejected = frame(&mut s, 850, [false, true], None);
    assert_eq!(rejected.selected, None);
    assert!(rejected.advance);

    let mut s = interrupt_normal();
    let returning = frame(&mut s, 110, [true, false], None);
    assert_eq!(returning.owner, Some(0));
    let quiet = frame(&mut s, 120, [false, false], Some(OPEN));
    assert_eq!(quiet.owner, Some(0));
    assert_eq!(quiet.audible, None);
    let gone = frame(&mut s, 170, [false, false], Some(OPEN));
    assert_eq!(gone.owner, None);
    assert_eq!(gone.audible, None);
}

#[test]
fn confirmed_priority_displaces_then_resumes_active_call_ahead_of_normal_ties() {
    let mut s = selector(&[0, 1, 0]).with_priority_interruption(true);
    let original = GateReport { index: 2, ..OPEN };
    let all = [true, true, true];
    frame(&mut s, 10, [false, false, true], None);
    frame(&mut s, 50, [false, false, true], Some(original));
    frame(&mut s, 60, all, Some(original));
    let switched = frame(&mut s, 100, all, Some(PRIORITY));
    assert_eq!(switched.owner, Some(1));
    assert_eq!(switched.audible, Some(1));
    let closed = GateReport { index: 1, ..CLOSED };
    frame(&mut s, 110, all, Some(closed));
    let resume = frame(&mut s, 160, all, Some(closed));
    assert_eq!(resume.selected, Some(2));
    assert_eq!(resume.owner, None);
    assert_eq!(frame(&mut s, 200, all, Some(original)).audible, Some(2));
}

#[test]
fn reset_forgets_probes_owners_and_rejections_on_the_new_sample_clock() {
    let mut s = interrupt_normal();
    frame(&mut s, 850, [true, true], None);
    s.reset();
    let fresh = frame(&mut s, 10, [true, true], None);
    assert_eq!(fresh.selected, Some(1));
    assert_eq!(fresh.owner, None);
    assert_eq!(fresh.audible, None);
}

#[test]
fn fresh_priority_gets_a_turn_if_previous_call_reopens_after_hang() {
    let mut s = selector(&[0, 1]);
    frame(&mut s, 10, [true, false], None);
    frame(&mut s, 50, [true, false], Some(OPEN));
    frame(&mut s, 60, [false, true], Some(CLOSED));
    let next = frame(&mut s, 120, [true, true], Some(OPEN));
    assert_eq!(next.owner, None);
    assert_eq!(next.selected, Some(1));
}

#[test]
fn short_detector_dropout_during_a_failed_probe_preserves_the_owner() {
    let mut s = interrupt_normal();
    assert_eq!(frame(&mut s, 110, [false, true], None).owner, Some(0));
    // The priority nomination also disappears. Return in silence even
    // though the normal channel is still between detector nominations.
    let returning = frame(&mut s, 120, [false, false], None);
    assert_eq!(returning.owner, Some(0));
    assert_eq!(returning.selected, Some(0));
    assert_eq!(returning.audible, None);
    assert_eq!(frame(&mut s, 130, [false, false], Some(OPEN)), returning);
    assert_eq!(frame(&mut s, 150, [true, false], Some(OPEN)), returning);
    assert_eq!(
        frame(&mut s, 250, [true, false], Some(OPEN)).audible,
        Some(0)
    );
}

#[test]
fn failed_probe_reacquires_only_if_the_drop_was_shorter_than_hang() {
    for (recovery, expected_owner) in [(159, Some(0)), (160, None)] {
        let mut s = interrupt_normal();
        frame(&mut s, 110, [false, true], None);
        let restored = frame(&mut s, recovery, [true, true], None);
        assert_eq!(restored.owner, expected_owner);
        let rejected = frame(&mut s, 170, [true, false], None);
        assert_eq!(rejected.owner, expected_owner);
        assert_eq!(rejected.audible, None);
        // After expiry, the new nomination gets an ordinary fresh probe.
        assert_eq!(rejected.selected, Some(0));
        assert_eq!(
            frame(&mut s, 210, [true, false], Some(OPEN)).audible,
            Some(0)
        );
    }
}
