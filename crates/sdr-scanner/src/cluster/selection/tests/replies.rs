use super::*;

const CALL: GateReport = GateReport { voice: SNR, ..OPEN };
const QUIET: GateReport = GateReport {
    voice: SNR,
    ..CLOSED
};
const VERIFYING: GateReport = GateReport {
    audio_open: false,
    ..CALL
};

fn listening(hang_ms: u32, sweep: bool) -> ClusterSelector {
    let ch = ScannerChannel {
        hang_ms,
        ..channel(0)
    };
    let mut s = for_window(&[ch], &window(&[0]), RATE, SNR).expect("inherited voice");
    if sweep {
        s.start_sweep(0, |_| false);
    }
    frame(&mut s, 10, [true], None);
    assert_eq!(frame(&mut s, 150, [true], Some(CALL)).audible, Some(0));
    s
}

#[test]
fn only_a_reply_already_present_before_expiry_can_complete() {
    for arrival in [249, 250, 251] {
        let mut s = listening(50, false);
        let hanging = frame(&mut s, 200, [false], Some(QUIET));
        assert_eq!(hanging.owner, Some(0));
        assert_eq!(hanging.audible, None);
        let attempt = frame(&mut s, arrival, [true], Some(VERIFYING));
        if arrival < 250 {
            assert_eq!(attempt, hanging);
            assert_eq!(frame(&mut s, 250, [true], Some(CALL)).audible, Some(0));
        } else {
            assert!(attempt.advance);
            assert_eq!(attempt.owner, None);
        }
    }
}

#[test]
fn flicker_cannot_restart_the_first_voice_budget() {
    let mut s = listening(50, false);
    let hanging = frame(&mut s, 200, [false], Some(QUIET));
    frame(&mut s, 210, [true], Some(VERIFYING));
    frame(&mut s, 220, [false], Some(QUIET));
    frame(&mut s, 240, [true], Some(VERIFYING));
    let deadline = 210 + u64::from(VOICE_PROBE_MS);
    assert_eq!(
        frame(&mut s, deadline - 1, [true], Some(VERIFYING)),
        hanging
    );
    let late = frame(&mut s, deadline, [true], Some(CALL));
    assert!(late.advance);
    assert_eq!(late.audible, None);
}

#[test]
fn a_reply_that_used_its_budget_does_not_buy_extra_time_on_a_long_hang() {
    let mut s = listening(2_000, false);
    let hanging = frame(&mut s, 200, [false], Some(QUIET));
    frame(&mut s, 450, [true], Some(VERIFYING));
    // The voice allowance ran out at 800 ms. This carrier cannot
    // extend the 2,000 ms hang or claim a fresh budget at expiry.
    assert_eq!(frame(&mut s, 2_199, [true], Some(VERIFYING)), hanging);
    let late = frame(&mut s, 2_200, [true], Some(CALL));
    assert!(late.advance);
    assert_eq!(late.audible, None);
}

#[test]
fn missing_closed_or_mismatched_gates_end_verification_after_expiry() {
    for gate in [
        None,
        Some(QUIET),
        Some(OPEN),
        Some(GateReport {
            carrier: Carrier::Calibrating,
            ..VERIFYING
        }),
    ] {
        let mut s = listening(50, false);
        frame(&mut s, 200, [false], Some(QUIET));
        frame(&mut s, 240, [true], Some(VERIFYING));
        assert!(frame(&mut s, 250, [true], Some(VERIFYING)).hanging);
        assert!(frame(&mut s, 260, [true], gate).advance);
    }
}

#[test]
fn voice_loss_and_calibration_do_not_count_as_a_carrier_drop() {
    let mut s = listening(50, false);
    frame(&mut s, 200, [true], Some(VERIFYING));
    frame(
        &mut s,
        210,
        [true],
        Some(GateReport {
            carrier: Carrier::Calibrating,
            ..VERIFYING
        }),
    );
    frame(&mut s, 240, [true], Some(VERIFYING));
    assert!(frame(&mut s, 250, [true], Some(VERIFYING)).advance);
}

#[test]
fn a_silent_carrier_tail_preserves_the_next_reply_budget() {
    let mut s = listening(600, false);
    frame(&mut s, 200, [true], Some(VERIFYING));
    frame(&mut s, 740, [false], Some(QUIET));
    frame(&mut s, 760, [true], Some(VERIFYING));
    assert!(frame(&mut s, 800, [true], Some(VERIFYING)).hanging);
    assert_eq!(frame(&mut s, 860, [true], Some(CALL)).audible, Some(0));
}

#[test]
fn a_confirmed_tone_can_wait_for_voice_only_until_the_original_deadline() {
    let tone = CtcssMode::Tone(118.8);
    let ch = ScannerChannel {
        ctcss: Some(tone),
        ..channel(0)
    };
    let mut s = for_window(&[ch], &window(&[0]), RATE, SNR).expect("tone and voice");
    let call = GateReport {
        ctcss: tone,
        ..CALL
    };
    let quiet = GateReport {
        ctcss: tone,
        ..QUIET
    };
    let voice = GateReport {
        ctcss: tone,
        ..VERIFYING
    };
    let both = GateReport {
        tone_pending: true,
        ..voice
    };
    let deadline = 1350 + u64::from(CTCSS_PROBE_MS);
    for (confirmed_at, accepted) in [(deadline - 1, true), (deadline, false)] {
        s.reset();
        frame(&mut s, 10, [true], None);
        assert_eq!(frame(&mut s, 1300, [true], Some(call)).audible, Some(0));
        let hanging = frame(&mut s, 1310, [false], Some(quiet));
        frame(&mut s, 1350, [true], Some(both));
        assert_eq!(frame(&mut s, 1360, [true], Some(both)), hanging);
        assert_eq!(frame(&mut s, 2550, [true], Some(voice)), hanging);
        let result = frame(&mut s, confirmed_at, [true], Some(call));
        assert_eq!(result.advance, !accepted);
        assert_eq!(result.audible, accepted.then_some(0));
    }
}

#[test]
fn range_search_and_zero_hang_keep_their_deadlines() {
    let mut s = listening(50, true);
    frame(&mut s, 200, [false], Some(QUIET));
    frame(&mut s, 240, [true], Some(VERIFYING));
    assert!(frame(&mut s, 250, [true], Some(VERIFYING)).advance);

    let mut s = listening(0, false);
    assert!(frame(&mut s, 200, [false], Some(QUIET)).advance);
}
