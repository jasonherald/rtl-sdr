mod lockouts;
mod replay;

use super::*;
use crate::cluster::{ClusterConfig, ClusterSquelch, ScanCluster};
use crate::range::RangeSettings;
use crate::{ChannelKey, ScannerChannel};
use sdr_types::DemodMode;

const SESSION: u64 = 17;
const STOP: Command = Command::Stop { session: SESSION };
const A: u64 = 146_000_000;
const B: u64 = A + 12_500;
const C: u64 = B + 12_500;
const CENTER: u64 = A - 25_000;
const RATE: u32 = 200_000;
const MS: u64 = 200;
const OPEN: Option<bool> = Some(true);
const CLOSED: Option<bool> = Some(false);

fn grid(direction: Direction, upper: u64) -> FrequencyGrid {
    RangeSettings {
        direction,
        dwell_ms: 100,
        hang_ms: 500,
        ..RangeSettings::new(A, upper)
    }
    .grid()
    .expect("valid search")
}

fn receiver(hz: &[u64]) -> ClusterReceiver {
    let channels: Vec<_> = hz
        .iter()
        .map(|&frequency_hz| ScannerChannel {
            key: ChannelKey {
                name: String::new(),
                frequency_hz,
            },
            demod_mode: DemodMode::Nfm,
            bandwidth: 12_500.0,
            priority: 0,
            voice_squelch: None,
            ctcss: None,
            dwell_ms: 100,
            hang_ms: 500,
        })
        .collect();
    let window = ScanCluster {
        center_hz: CENTER,
        center_range_hz: CENTER..=CENTER,
        channel_indices: (0..channels.len()).collect(),
    };
    let config = ClusterConfig {
        squelch: ClusterSquelch::Manual(-40.0),
        ..ClusterConfig::default()
    };
    ClusterReceiver::new(&channels, &window, CENTER, f64::from(RATE), config).expect("legal window")
}

fn settle(s: &mut RangeSweep) {
    let v = s.status().visit;
    let rx = receiver(&s.windows[v.window]);
    s.settled(v, rx).expect("after hardware settlement");
}

fn single(upper: u64) -> RangeSweep {
    let g = grid(Direction::Up, upper);
    let window: Vec<_> = g.centers().collect();
    let mut s = RangeSweep::new(SESSION, g, [window.as_slice()], &BTreeSet::new()).expect("plan");
    settle(&mut s);
    s
}

// One detector callback and the gate on the previously selected path.
// Absolute times are in milliseconds since the settled visit began.
fn frame<const N: usize>(s: &mut RangeSweep, ms: u64, rf: [bool; N], gate: Option<bool>) -> Update {
    let end = ms * MS;
    let selection = s
        .receiver
        .as_mut()
        .expect("settled")
        .test_frame(end, rf, gate);
    let hz = &s.windows[s.status.visit.window];
    let update = s.status.observe(selection, end, hz);
    if selection.advance {
        s.skipped.clear();
        if s.windows.len() > 1 {
            s.advance();
        } else {
            s.after = None;
        }
    }
    update
}

fn confirm(s: &mut RangeSweep) -> Target {
    assert_eq!(frame(s, 10, [true], None).status.phase, Phase::Verifying);
    frame(s, 50, [true], OPEN)
        .status
        .owner()
        .expect("confirmed")
}

#[test]
fn invalid_order_holes_and_lockouts_are_not_silent() {
    let g = grid(Direction::Down, C);
    for windows in [
        vec![&[C, A][..]],
        vec![&[A, B, C]],
        vec![&[C, B], &[B, A]],
        vec![&[C, B], &[], &[A]],
    ] {
        assert!(matches!(
            RangeSweep::new(SESSION, g, windows, &BTreeSet::new()),
            Err(SweepError::InvalidPlan)
        ));
    }
    assert!(matches!(
        RangeSweep::new(SESSION, g, [&[C, B, A][..]], &BTreeSet::from([A + 1])),
        Err(SweepError::InvalidPlan)
    ));
}

#[test]
fn confirmation_starts_each_dwell_and_old_visits_never_match_after_wrap() {
    for (direction, centers) in [(Direction::Up, [A, B]), (Direction::Down, [B, A])] {
        let mut s = RangeSweep::new(
            SESSION,
            grid(direction, B),
            centers.chunks(1),
            &BTreeSet::new(),
        )
        .expect("plan");
        let initial = s.status().visit;
        assert!(matches!(
            s.settled(initial, receiver(&centers[1..])),
            Err(SweepError::WrongReceiver)
        ));
        for serial in 0..4 {
            let v = s.status().visit;
            assert_eq!((v.serial, v.window), (serial, (serial % 2) as usize));
            assert_eq!(s.status().phase, Phase::Tuning);
            assert!(matches!(
                s.push(v, &[], |_, _| {}),
                Err(SweepError::WrongVisit)
            ));
            if serial != 0 {
                assert!(matches!(
                    s.settled(initial, receiver(&centers[..1])),
                    Err(SweepError::WrongVisit)
                ));
            }
            settle(&mut s);
            assert!(matches!(
                s.settled(v, receiver(&centers[..1])),
                Err(SweepError::WrongVisit)
            ));
            frame(&mut s, 99, [false], None);
            assert_eq!(s.status().phase, Phase::Searching);
            frame(&mut s, 100, [false], None);
            assert!(matches!(
                s.push(v, &[], |_, _| {}),
                Err(SweepError::WrongVisit)
            ));
        }
        assert_eq!(
            s.command(STOP).expect("stop during tune").status.phase,
            Phase::Stopped
        );
    }
}

#[test]
fn competitors_follow_direction_rejection_and_late_arrival() {
    for (direction, [first, second, last]) in
        [(Direction::Up, [A, B, C]), (Direction::Down, [C, B, A])]
    {
        let hz = [first, second, last];
        let mut s = RangeSweep::new(
            SESSION,
            grid(direction, C),
            [hz.as_slice()],
            &BTreeSet::new(),
        )
        .expect("plan");
        settle(&mut s);
        // Both initial candidates could outlast dwell. Only the first gets
        // to try, and a rejected persistent carrier must yield to its peer.
        frame(&mut s, 10, [true, true, false], None);
        let rejected = frame(&mut s, 10_000, [true, true, false], CLOSED);
        assert_eq!(rejected.status.phase, Phase::Verifying);
        assert_eq!(rejected.retired, None);
        let call = frame(&mut s, 10_040, [true; 3], OPEN)
            .status
            .owner()
            .expect("second");
        assert_eq!(call.frequency_hz, second);
        assert_eq!(
            frame(&mut s, 70_000, [true; 3], OPEN).status.owner(),
            Some(call)
        );
        frame(&mut s, 70_010, [true, false, true], CLOSED);
        assert_eq!(
            frame(&mut s, 70_510, [true, false, true], CLOSED).retired,
            Some(call)
        );
        assert_eq!(
            frame(&mut s, 70_550, [true; 3], OPEN)
                .status
                .owner()
                .expect("late")
                .frequency_hz,
            last
        );
        assert_eq!(s.command(Command::Lockout(call)), None);
    }
}

#[test]
fn rejected_pulses_and_missing_gate_reports_cannot_starve_the_next_visit() {
    let mut s = RangeSweep::new(
        SESSION,
        grid(Direction::Up, C),
        [&[A, B][..], &[C]],
        &BTreeSet::new(),
    )
    .expect("plan");
    settle(&mut s);
    frame(&mut s, 10, [true, false], None);
    frame(&mut s, 20, [false, true], CLOSED);
    frame(&mut s, 30, [true, false], CLOSED);
    assert_eq!(
        frame(&mut s, 100, [true; 2], None).status.phase,
        Phase::Searching
    );
    assert_eq!(s.status().visit.window, 1);
    settle(&mut s);
    frame(&mut s, 99, [true], None);
    frame(&mut s, 10_000, [true], None);
    assert_eq!(s.status().visit.window, 0);
}

#[test]
fn a_latched_carrier_requires_post_settle_confirmation() {
    let mut s = single(A);
    frame(&mut s, 10, [true], None);
    for (ms, gate) in [(20, OPEN), (40, None), (139, OPEN)] {
        assert_eq!(frame(&mut s, ms, [true], gate).status.owner(), None);
    }
    assert!(frame(&mut s, 140, [true], OPEN).status.owner().is_some());
}

#[test]
fn reopen_before_but_not_at_expiry_keeps_the_same_call_and_resets_hang() {
    let mut s = single(A);
    let call = confirm(&mut s);
    // No fresh gate means silence, not a measured close.
    assert_eq!(
        frame(&mut s, 55, [false], None).status.phase,
        Phase::Listening
    );
    frame(&mut s, 60, [false], CLOSED);
    assert_eq!(frame(&mut s, 559, [true], OPEN).status.owner(), Some(call));
    frame(&mut s, 560, [false], CLOSED);
    assert_eq!(
        frame(&mut s, 1_059, [false], CLOSED).status.phase,
        Phase::Waiting
    );
    let end = frame(&mut s, 1_060, [true], OPEN);
    assert_eq!(end.retired, Some(call));
    assert_eq!(end.status.owner(), None);
    assert_eq!(s.command(Command::Hold(call)), None);
    frame(&mut s, 1_070, [true], None);
    let next = frame(&mut s, 1_110, [true], OPEN)
        .status
        .owner()
        .expect("new call");
    assert_ne!(next, call);
    assert_eq!(s.command(Command::Skip(call)), None);
}

#[test]
fn hold_keeps_a_quiet_path_but_not_a_dead_call_or_a_stale_command() {
    let mut s = single(A);
    let first = confirm(&mut s);
    frame(&mut s, 60, [false], CLOSED);
    s.command(Command::Hold(first)).expect("hold during hang");
    let end = frame(&mut s, 560, [false], CLOSED);
    assert_eq!(end.retired, Some(first));
    assert_eq!(end.status.phase, Phase::HeldQuiet);
    assert_eq!(frame(&mut s, 90_000, [true], CLOSED).retired, None);
    assert_eq!(frame(&mut s, 90_010, [false], OPEN).status.owner(), None);
    let second = frame(&mut s, 90_020, [true], OPEN)
        .status
        .owner()
        .expect("new call");
    assert_ne!(second, first);
    assert_eq!(s.command(Command::Lockout(first)), None);
    let resumed = s
        .command(Command::Resume(second))
        .expect("resume while active");
    assert_eq!(resumed.status.owner(), Some(second));
    assert!(!resumed.status.held);
    assert_eq!(s.command(Command::Resume(second)), None);
    frame(&mut s, 90_030, [false], CLOSED);
    assert_eq!(frame(&mut s, 90_530, [false], CLOSED).retired, Some(second));
    assert_eq!(s.status().phase, Phase::Searching);
}

#[test]
fn resume_during_hang_or_after_expiry_moves_on_and_retires_once() {
    for expired in [false, true] {
        let mut s = single(A);
        let owner = confirm(&mut s);
        s.command(Command::Hold(owner)).expect("hold");
        frame(&mut s, 60, [false], CLOSED);
        if expired {
            assert_eq!(frame(&mut s, 560, [false], CLOSED).retired, Some(owner));
        }
        let resume = s
            .command(Command::Resume(owner))
            .expect("resume while quiet");
        assert_eq!(resume.retired, (!expired).then_some(owner));
        assert_eq!(resume.status.phase, Phase::Searching);
        assert!(!resume.status.held);
    }
}

#[test]
fn skipped_singleton_sits_out_a_full_dwell_without_requesting_a_tune() {
    let mut s = single(A);
    let first = confirm(&mut s);
    s.command(Command::Hold(first)).expect("pin");
    let skipped = s.command(Command::Skip(first)).expect("skip");
    assert_eq!(skipped.retired, Some(first));
    assert!(!skipped.status.held);
    assert!(s.lockouts().is_empty());
    for ms in [51, 100, 149, 150] {
        assert_eq!(
            frame(&mut s, ms, [true], None).status.phase,
            Phase::Searching
        );
    }
    assert_eq!(
        frame(&mut s, 151, [true], None).status.phase,
        Phase::Verifying
    );
    let second = frame(&mut s, 191, [true], OPEN)
        .status
        .owner()
        .expect("retried");
    assert_eq!(first.visit, second.visit);
    assert_eq!(s.command(Command::Lockout(first)), None);
    assert!(s.lockouts().is_empty());
}

#[test]
fn multiple_skips_in_one_pass_give_each_peer_a_turn() {
    let mut s = single(C);
    for (ms, hz) in [(10, A), (60, B), (110, C), (270, A)] {
        frame(&mut s, ms, [true; 3], None);
        let owner = frame(&mut s, ms + 40, [true; 3], OPEN)
            .status
            .owner()
            .expect("next");
        assert_eq!(owner.frequency_hz, hz);
        s.command(Command::Skip(owner)).expect("skip");
        if hz == C {
            assert_eq!(
                frame(&mut s, 250, [true; 3], None).status.phase,
                Phase::Searching
            );
        }
    }
}

#[test]
fn stop_cancels_probe_hang_or_hold_exactly_once() {
    for state in [
        Phase::Verifying,
        Phase::Listening,
        Phase::Waiting,
        Phase::HeldQuiet,
    ] {
        let mut s = single(A);
        frame(&mut s, 10, [true], None);
        if state != Phase::Verifying {
            let t = frame(&mut s, 50, [true], OPEN)
                .status
                .owner()
                .expect("call");
            s.command(Command::Hold(t)).expect("hold");
            if state != Phase::Listening {
                frame(&mut s, 60, [false], CLOSED);
            }
            if state == Phase::HeldQuiet {
                frame(&mut s, 560, [false], CLOSED);
            }
        }
        let before = s.status();
        assert_eq!(before.phase, state);
        let end = s.command(STOP).expect("stop");
        assert_eq!(end.retired, before.owner());
        assert_eq!(end.status.phase, Phase::Stopped);
        assert_eq!(end.status.target, None);
        assert!(!end.status.held);
        assert_eq!(s.command(STOP), None);
        assert!(s.push(before.visit, &[], |_, _| {}).is_err());
    }
}

#[test]
fn a_direct_handoff_retires_the_old_target_and_rejects_its_commands() {
    let mut s = single(B);
    frame(&mut s, 10, [true; 2], None);
    let old = frame(&mut s, 50, [true; 2], OPEN)
        .status
        .owner()
        .expect("first");
    let handoff = Selection {
        selected: Some(1),
        owner: Some(1),
        audible: Some(1),
        ..Selection::default()
    };
    let update = s.status.observe(handoff, 60 * MS, &[A, B]);
    let new = update.status.owner().expect("second");
    assert_eq!(new.frequency_hz, B);
    assert_eq!(new.first_end_sample, 60 * MS);
    assert_eq!(update.retired, Some(old));
    assert_eq!(s.command(Command::Lockout(old)), None);
    let continuing = s.status.observe(handoff, 70 * MS, &[A, B]);
    assert_eq!(continuing.status.owner(), Some(new));
    assert_eq!(continuing.retired, None);
    assert!(
        s.command(Command::Hold(new))
            .expect("current target")
            .status
            .held
    );
}

/// Also if the channel that is locked out was the first of the grid.
#[test]
fn a_pass_starts_with_the_first_window_but_not_after_a_lockout() {
    let g = grid(Direction::Up, C);
    let mut s = RangeSweep::new(SESSION, g, [A, B, C].chunks(1), &BTreeSet::new()).expect("plan");
    assert!(s.starts_pass());
    settle(&mut s);
    let first = confirm(&mut s);
    s.command(Command::Lockout(first)).expect("lock out first");
    let locked = BTreeSet::from([A]);
    s.replan(first.visit, [B, C].chunks(1), &locked)
        .expect("plan");
    assert_eq!(s.status().visit.window, 0);
    assert!(!s.starts_pass());
    for starts in [false, true] {
        settle(&mut s);
        frame(&mut s, 100, [false], None);
        assert_eq!(s.starts_pass(), starts);
    }
}
