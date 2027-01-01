//! Each change of the state says why, and each hop how its channel was
//! chosen.
use super::*;
use crate::change::Pick;
use SquelchState::{Calibrating, Closed, Open, PendingTone, PendingVoice};

/// Past the time for all checks of a visit.
const CHECKS_PASS: u32 = CTCSS_PROBE_MS * (RATE / 1_000) + TICK_PAST_DWELL;

/// The state and the reason of the one change in `commands`.
#[track_caller]
fn change(commands: &[ScannerCommand]) -> (ScannerState, &'static str) {
    let changes: Vec<_> = commands
        .iter()
        .filter_map(|command| match command {
            ScannerCommand::StateChanged { state, reason, .. } => Some((*state, reason.name())),
            _ => None,
        })
        .collect();
    assert_eq!(changes.len(), 1, "{commands:?}");
    changes[0]
}

fn edge(state: SquelchState) -> ScannerEvent {
    ScannerEvent::SquelchEdge(state)
}

fn arrived() -> Scanner {
    let (mut scanner, ..) = enabled_scanner_ab();
    scanner.handle_event(tick(TICK_PAST_SETTLE));
    scanner
}

/// A scanner that has heard a call on A, longer than it takes to confirm one
/// that was there on arrival.
fn listening() -> Scanner {
    let mut scanner = arrived();
    scanner.handle_event(edge(Open));
    scanner
}

#[test]
fn a_change_on_the_same_channel_says_why() {
    let (mut scanner, ..) = enabled_scanner_ab();
    let settled = scanner.handle_event(tick(TICK_PAST_SETTLE));
    assert_eq!(change(&settled), (ScannerState::Dwelling, "arrived"));
    let opened = scanner.handle_event(edge(Open));
    assert_eq!(change(&opened), (ScannerState::Listening, "opened"));
    let closed = scanner.handle_event(edge(Closed));
    assert_eq!(change(&closed), (ScannerState::Hanging, "carrier_ended"));
    let reply = scanner.handle_event(edge(Open));
    assert_eq!(change(&reply), (ScannerState::Listening, "reply"));

    for (gate, expected) in [
        (PendingTone, (ScannerState::Hanging, "tone_lost")),
        (PendingVoice, (ScannerState::Hanging, "voice_lost")),
        (Calibrating, (ScannerState::Dwelling, "squelch_restarted")),
    ] {
        let lost = listening().handle_event(edge(gate));
        assert_eq!(change(&lost), expected);
    }
}

#[test]
fn a_carrier_that_was_there_on_arrival_says_so() {
    for (gate, reason) in [
        (Closed, "closed_on_arrival"),
        (PendingTone, "closed_on_arrival"),
        (Calibrating, "squelch_restarted"),
    ] {
        let (mut scanner, ..) = enabled_scanner_ab();
        scanner.handle_event(edge(Open));
        let found = scanner.handle_event(tick(TICK_PAST_SETTLE));
        assert_eq!(change(&found), (ScannerState::Listening, "open_on_arrival"));
        let gone = scanner.handle_event(edge(gate));
        assert_eq!(change(&gone), (ScannerState::Dwelling, reason));
    }
}

#[test]
fn a_hop_says_why_the_scanner_left() {
    for (gate, reason) in [
        (Closed, "dwell_over"),
        (Calibrating, "not_settled"),
        (PendingTone, "tone_not_confirmed"),
        (PendingVoice, "voice_not_confirmed"),
    ] {
        let mut scanner = arrived();
        scanner.handle_event(edge(gate));
        let hop = scanner.handle_event(tick(CHECKS_PASS));
        assert_eq!(change(&hop), (ScannerState::Retuning, reason));
    }
    // One block can take the scanner past the settle time and the dwell.
    let (mut scanner, ..) = enabled_scanner_ab();
    let hop = scanner.handle_event(tick(TICK_PAST_SETTLE + TICK_PAST_DWELL));
    assert_eq!(change(&hop), (ScannerState::Retuning, "dwell_over"));

    let mut scanner = listening();
    scanner.handle_event(edge(Closed));
    let hop = scanner.handle_event(tick(TICK_PAST_HANG));
    assert_eq!(change(&hop), (ScannerState::Retuning, "hang_over"));
}

#[test]
fn what_the_user_does_to_a_scan_is_a_reason() {
    let (mut scanner, key_a, key_b) = enabled_scanner_ab();
    let list = |names: &[(&str, u64)]| {
        ScannerEvent::ChannelsChanged(names.iter().map(|&(name, hz)| ch(name, hz, 0)).collect())
    };
    let mut step = |event| change(&scanner.handle_event(event));
    let retuning = |reason| (ScannerState::Retuning, reason);
    let idle = |reason| (ScannerState::Idle, reason);
    assert_eq!(
        step(ScannerEvent::LockoutChannel(key_a.clone())),
        retuning("locked_out")
    );
    assert_eq!(
        step(ScannerEvent::LockoutChannel(key_b)),
        idle("locked_out")
    );
    assert_eq!(
        step(ScannerEvent::UnlockChannel(key_a)),
        retuning("unlocked")
    );
    assert_eq!(
        step(list(&[("C", 155_000_000)])),
        retuning("channels_changed")
    );
    assert_eq!(step(list(&[])), idle("channels_changed"));
    assert_eq!(step(list(&[])), idle("channels_added"));
    assert_eq!(
        step(list(&[("A", 146_520_000)])),
        retuning("channels_added")
    );
    assert_eq!(step(ScannerEvent::SetEnabled(false)), idle("disabled"));
    assert_eq!(step(ScannerEvent::SetEnabled(true)), retuning("enabled"));
}

/// The frequency and the pick of each of the next `hops` hops.
fn picks(scanner: &mut Scanner, first: &[ScannerCommand], hops: usize) -> Vec<(u64, Pick)> {
    let of = |commands: &[ScannerCommand]| {
        let hz = commands.iter().find_map(|command| match command {
            ScannerCommand::Retune { freq_hz, .. } => Some(*freq_hz),
            _ => None,
        });
        let pick = commands.iter().find_map(|command| match command {
            ScannerCommand::StateChanged { pick, .. } => *pick,
            _ => None,
        });
        hz.zip(pick).expect("a hop")
    };
    let mut picks = vec![of(first)];
    for _ in 1..hops {
        scanner.handle_event(tick(TICK_PAST_SETTLE));
        picks.push(of(&scanner.handle_event(tick(TICK_PAST_DWELL))));
    }
    picks
}

#[test]
fn a_rotation_starts_at_the_first_channel_and_a_priority_check_does_not_end_it() {
    use Pick::{NewRotation, PriorityCheck, SameRotation};
    const CHANNELS: u64 = 7;
    let mut list = vec![ch("P", SWEEP_PRIORITY_HZ, 1)];
    list.extend((0..CHANNELS).map(|i| ch(&format!("N{i}"), normal_channel_hz(i), 0)));
    let mut scanner = Scanner::new();
    scanner.handle_event(ScannerEvent::ChannelsChanged(list));
    let first = scanner.handle_event(ScannerEvent::SetEnabled(true));
    let seen = picks(&mut scanner, &first, 9);
    let n = normal_channel_hz;
    let expected = [
        (n(0), NewRotation),
        (n(1), SameRotation),
        (n(2), SameRotation),
        (n(3), SameRotation),
        (n(4), SameRotation),
        (SWEEP_PRIORITY_HZ, PriorityCheck),
        (n(5), SameRotation),
        (n(6), SameRotation),
        (n(0), NewRotation),
    ];
    assert_eq!(seen, expected);
}

/// The end of the list is never reached here, and neither is its start.
#[test]
fn a_rotation_also_ends_where_the_last_channels_are_locked_out() {
    use Pick::{NewRotation, SameRotation};
    let hz = [146_000_000, 147_000_000, 148_000_000, 149_000_000];
    for priority in [0, 1] {
        let list: Vec<_> = hz.iter().map(|&hz| ch("x", hz, priority)).collect();
        let keys = [list[0].key.clone(), list[3].key.clone()];
        let mut scanner = Scanner::new();
        scanner.handle_event(ScannerEvent::ChannelsChanged(list));
        for key in keys {
            scanner.handle_event(ScannerEvent::LockoutChannel(key));
        }
        let first = scanner.handle_event(ScannerEvent::SetEnabled(true));
        let seen = picks(&mut scanner, &first, 5);
        let expected = [
            (hz[1], NewRotation),
            (hz[2], SameRotation),
            (hz[1], NewRotation),
            (hz[2], SameRotation),
            (hz[1], NewRotation),
        ];
        assert_eq!(seen, expected, "priority {priority}");
    }
}
