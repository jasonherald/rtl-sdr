use super::*;

fn tone_scan() -> Scanner {
    let mut s = Scanner::new();
    let mut first = ch("A", 146_520_000, 0);
    first.ctcss = Some(sdr_radio::af_chain::CtcssMode::Tone(118.8));
    s.handle_event(ScannerEvent::ChannelsChanged(vec![
        first,
        ch("B", 162_550_000, 0),
    ]));
    s.handle_event(ScannerEvent::SetEnabled(true));
    s
}

#[test]
fn calibration_overlaps_settle_and_preserves_dwell_after_readiness() {
    let mut s = tone_scan();
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Calibrating));
    s.handle_event(tick(RATE / 2));
    assert_eq!(s.state(), ScannerState::Dwelling);
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Closed));
    let dwell = DEFAULT_DWELL_MS * RATE / 1000;
    s.handle_event(tick(dwell - 1));
    assert_eq!(s.state(), ScannerState::Dwelling);
    assert!(has_retune(&s.handle_event(tick(1))));
}

#[test]
fn a_stalled_calibration_cannot_freeze_the_rotation() {
    let mut s = tone_scan();
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Calibrating));
    let limit = (CTCSS_PROBE_MS + DEFAULT_DWELL_MS) * RATE / 1000;
    s.handle_event(tick(limit - 1));
    assert_eq!(s.state(), ScannerState::Dwelling);
    assert!(has_retune(&s.handle_event(tick(1))));
}

#[test]
fn calibration_does_not_add_a_second_timeout_to_tone_verification() {
    let mut s = tone_scan();
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Calibrating));
    s.handle_event(tick(RATE));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::PendingTone));
    s.handle_event(tick(CTCSS_PROBE_MS * RATE / 1000 - RATE - 1));
    assert_eq!(s.state(), ScannerState::Dwelling);
    assert!(has_retune(&s.handle_event(tick(1))));
}

#[test]
fn enabling_auto_squelch_during_a_call_mutes_without_an_artificial_hang() {
    let mut s = tone_scan();
    s.handle_event(tick(TICK_PAST_SETTLE));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Open));
    assert_eq!(s.state(), ScannerState::Listening);
    let commands = s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Calibrating));
    assert_eq!(s.state(), ScannerState::Dwelling);
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, ScannerCommand::MuteAudio(true)))
    );
    s.handle_event(tick(RATE / 2));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Open));
    assert_eq!(s.state(), ScannerState::Listening);
}

#[test]
fn recalibration_after_a_confirmed_call_gets_only_one_fresh_budget() {
    let mut s = tone_scan();
    let calibrating = ScannerEvent::SquelchEdge(SquelchState::Calibrating);
    s.handle_event(calibrating.clone());
    s.handle_event(tick(RATE));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Open));
    assert_eq!(s.state(), ScannerState::Listening);

    s.handle_event(calibrating.clone());
    s.handle_event(tick(RATE));
    assert_eq!(s.state(), ScannerState::Dwelling);
    // Another restart before confirmation must not extend the deadline.
    s.handle_event(calibrating);
    let limit = (CTCSS_PROBE_MS + DEFAULT_DWELL_MS) * RATE / 1000;
    s.handle_event(tick(limit - RATE - 1));
    assert_eq!(s.state(), ScannerState::Dwelling);
    assert!(has_retune(&s.handle_event(tick(1))));
}

#[test]
fn a_voice_probe_is_bounded_across_carrier_flicker_and_rate_changes() {
    let mut s = tone_scan();
    let pending = ScannerEvent::SquelchEdge(SquelchState::PendingVoice);
    s.handle_event(pending.clone());
    s.handle_event(tick_at(12_500, 250_000)); // 50 ms
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Closed));
    s.handle_event(tick(RATE / 100));
    s.handle_event(pending);
    let remaining = (VOICE_PROBE_MS - 50) * RATE / 1000;
    s.handle_event(tick(remaining - 1));
    assert_eq!(s.state(), ScannerState::Dwelling);
    assert!(has_retune(&s.handle_event(tick(1))));
}

#[test]
fn voice_after_tone_cannot_extend_the_overall_confirmation_deadline() {
    let mut s = tone_scan();
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::PendingTone));
    s.handle_event(tick((CTCSS_PROBE_MS - 50) * RATE / 1000));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::PendingVoice));
    s.handle_event(tick(RATE / 20 - 1));
    assert_eq!(s.state(), ScannerState::Dwelling);
    assert!(has_retune(&s.handle_event(tick(1))));
}

#[test]
fn tone_loss_after_voice_closes_does_not_extend_the_original_hang() {
    let mut s = tone_scan();
    s.handle_event(tick(TICK_PAST_SETTLE));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Open));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::PendingVoice));
    s.handle_event(tick((DEFAULT_HANG_MS - 50) * RATE / 1000));
    assert!(s.is_transcript_tail());
    // The transmitter is still keyed. Losing its tone ends the trusted
    // audio tail, but cannot buy another verification window.
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::PendingTone));
    assert!(!s.is_transcript_tail());
    s.handle_event(tick(RATE / 20 - 1));
    assert_eq!(s.state(), ScannerState::Hanging);
    assert!(has_retune(&s.handle_event(tick(1))));
}

#[test]
fn tone_loss_on_the_original_carrier_preserves_the_next_reply_budget() {
    let mut s = tone_scan();
    s.handle_event(tick(TICK_PAST_SETTLE));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Open));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::PendingVoice));
    s.handle_event(tick(RATE / 10));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::PendingTone));
    s.handle_event(tick((DEFAULT_HANG_MS - 160) * RATE / 1000));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Closed));
    s.handle_event(tick(RATE / 100));
    // A fresh carrier with 50 ms left needs three full CTCSS windows.
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::PendingTone));
    s.handle_event(tick(1200 * RATE / 1000));
    assert_eq!(s.state(), ScannerState::Hanging);
    assert!(!s.is_transcript_tail());
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Open));
    assert_eq!(s.state(), ScannerState::Listening);
}

#[test]
fn a_silent_carrier_tail_preserves_time_to_check_a_late_reply() {
    let mut s = tone_scan();
    s.handle_event(tick(TICK_PAST_SETTLE));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Open));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::PendingVoice));
    // Most of a two-second hang passes before the original carrier ends.
    s.handle_event(tick((DEFAULT_HANG_MS - 60) * RATE / 1000));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Closed));
    s.handle_event(tick(RATE / 100));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::PendingVoice));
    s.handle_event(tick(RATE / 10));
    assert_eq!(s.state(), ScannerState::Hanging);
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Open));
    assert_eq!(s.state(), ScannerState::Listening);
}

#[test]
fn pending_tone_has_one_bounded_check_even_through_carrier_flicker() {
    let mut s = tone_scan();
    let pending = ScannerEvent::SquelchEdge(SquelchState::PendingTone);
    s.handle_event(pending.clone());
    s.handle_event(tick(TICK_PAST_SETTLE));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Closed));
    s.handle_event(tick(48));
    s.handle_event(pending);
    let budget = CTCSS_PROBE_MS * RATE / 1000;
    s.handle_event(tick(budget - TICK_PAST_SETTLE - 1));
    assert_eq!(s.state(), ScannerState::Dwelling);
    s.handle_event(tick(1));
    assert_eq!(s.state(), ScannerState::Retuning);
    assert_eq!(s.current_channel_key().expect("next bookmark").name, "B");
    // The pending carrier on A must not lengthen B's ordinary dwell.
    assert_eq!(hop_on_dwell_timeout(&mut s), Some(146_520_000));
}

#[test]
fn a_probe_can_span_settle_and_dwell_but_only_a_confirmation_unmutes() {
    for edge in [SquelchState::Closed, SquelchState::Open] {
        let mut s = tone_scan();
        s.handle_event(ScannerEvent::SquelchEdge(SquelchState::PendingTone));
        let commands = s.handle_event(tick(RATE));
        assert_eq!(s.state(), ScannerState::Dwelling);
        assert!(
            !commands
                .iter()
                .any(|cmd| matches!(cmd, ScannerCommand::MuteAudio(false)))
        );
        s.handle_event(ScannerEvent::SquelchEdge(edge));
        s.handle_event(tick(1));
        if edge == SquelchState::Closed {
            assert_eq!(s.state(), ScannerState::Retuning);
        } else {
            assert_eq!(s.state(), ScannerState::Listening);
            s.handle_event(ScannerEvent::SquelchEdge(SquelchState::PendingTone));
            assert_eq!(s.state(), ScannerState::Hanging);
            s.handle_event(tick(TICK_PAST_HANG));
            assert_eq!(s.state(), ScannerState::Retuning);
        }
    }
}

#[test]
fn a_quiet_tone_bookmark_uses_the_configured_dwell() {
    assert_eq!(hop_on_dwell_timeout(&mut tone_scan()), Some(162_550_000));
}

#[test]
fn dwell_elapsed_without_squelch_advances_to_next() {
    let mut s = Scanner::new();
    s.handle_event(ScannerEvent::ChannelsChanged(vec![
        ch("A", 146_520_000, 0),
        ch("B", 162_550_000, 0),
    ]));
    s.handle_event(ScannerEvent::SetEnabled(true));
    // Skip settle window.
    s.handle_event(tick(TICK_PAST_SETTLE));
    assert_eq!(s.state(), ScannerState::Dwelling);
    // Dwell is 100ms = 4800 samples at 48kHz. Tick past it.
    let commands = s.handle_event(tick(TICK_PAST_DWELL));
    assert_eq!(s.state(), ScannerState::Retuning);
    // Should have retuned to channel B (frequency 162_550_000).
    assert!(commands.iter().any(|c| matches!(
        c,
        ScannerCommand::Retune {
            freq_hz: 162_550_000,
            ..
        }
    )));
}

#[test]
fn channel_override_respected_for_dwell() {
    let mut s = Scanner::new();
    let mut longer = ch("L", 146_520_000, 0);
    longer.dwell_ms = 500;
    s.handle_event(ScannerEvent::ChannelsChanged(vec![
        longer,
        ch("N", 162_550_000, 0),
    ]));
    s.handle_event(ScannerEvent::SetEnabled(true));
    // Settle.
    s.handle_event(tick(TICK_PAST_SETTLE));
    // Default dwell would be 100ms = 4800 samples. Channel
    // overrides to 500ms = 24000 samples. Tick 5000 — should
    // still be Dwelling (not advanced) because override kicks in.
    s.handle_event(tick(TICK_PAST_DWELL));
    assert_eq!(s.state(), ScannerState::Dwelling);
    // Tick past 500ms → advance.
    s.handle_event(tick(TICK_PAST_OVERRIDE_DWELL));
    assert_eq!(s.state(), ScannerState::Retuning);
}

/// #759 — countdowns are wall-clock, not a sample count frozen at
/// the rate of the phase-entry tick: 50 ms of dwell at 250 ksps
/// plus 40 ms at 2.4 Msps is 90 ms, short of the 100 ms dwell.
#[test]
fn dwell_countdown_survives_a_sample_rate_change() {
    const LOW_RATE: u32 = 250_000;
    const HIGH_RATE: u32 = 2_400_000;
    let mut s = Scanner::new();
    s.handle_event(ScannerEvent::ChannelsChanged(vec![
        ch("A", 146_520_000, 0),
        ch("B", 162_550_000, 0),
    ]));
    s.handle_event(ScannerEvent::SetEnabled(true));
    // Settle (30 ms) exactly, then dwell starts from a clean seed.
    s.handle_event(tick_at(LOW_RATE * SETTLE_MS / 1000, LOW_RATE));
    assert_eq!(s.state(), ScannerState::Dwelling);
    s.handle_event(tick_at(LOW_RATE / 20, LOW_RATE)); // 50 ms
    assert_eq!(s.state(), ScannerState::Dwelling);
    let commands = s.handle_event(tick_at(HIGH_RATE / 25, HIGH_RATE)); // 40 ms
    assert_eq!(s.state(), ScannerState::Dwelling, "{commands:?}");
    let commands = s.handle_event(tick_at(HIGH_RATE / 50, HIGH_RATE)); // 20 ms → 110 ms
    assert!(has_retune(&commands), "{commands:?}");
}

/// #759 — the part of the settle-expiry block that overshoots the
/// settle window counts toward the dwell: 2000 samples at 48 kHz
/// is 30 ms settle + 11.7 ms of dwell, so 4300 more samples
/// (89.6 ms) complete the 100 ms dwell.
#[test]
fn dwell_is_charged_for_the_settle_overshoot() {
    // 89.6 ms at 48 kHz — completes the 100 ms dwell after the
    // 11.7 ms of settle overshoot charged by TICK_SETTLE_COMPLETE.
    const TICK_REMAINDER_OF_DWELL: u32 = 4300;
    let mut s = Scanner::new();
    s.handle_event(ScannerEvent::ChannelsChanged(vec![
        ch("A", 146_520_000, 0),
        ch("B", 162_550_000, 0),
    ]));
    s.handle_event(ScannerEvent::SetEnabled(true));
    s.handle_event(tick(TICK_SETTLE_COMPLETE));
    assert_eq!(s.state(), ScannerState::Dwelling);
    let commands = s.handle_event(tick(TICK_REMAINDER_OF_DWELL));
    assert!(has_retune(&commands), "{commands:?}");
}

/// #759 — a settle-expiry block that overshoots the whole dwell
/// (a 64 K block at a low rate) advances immediately instead of
/// waiting a further full dwell.
#[test]
fn settle_block_overshooting_the_whole_dwell_advances_immediately() {
    let mut s = Scanner::new();
    s.handle_event(ScannerEvent::ChannelsChanged(vec![
        ch("A", 146_520_000, 0),
        ch("B", 162_550_000, 0),
    ]));
    s.handle_event(ScannerEvent::SetEnabled(true));
    // 200 ms at 48 kHz: 30 ms settle + 100 ms dwell + 70 ms spare.
    let commands = s.handle_event(tick(RATE / 5));
    assert_eq!(s.state(), ScannerState::Retuning, "{commands:?}");
    assert!(commands.iter().any(|c| matches!(
        c,
        ScannerCommand::Retune {
            freq_hz: 162_550_000,
            ..
        }
    )));
}

/// CR round 2 on PR #798 — tick durations must not be rounded up
/// per event: at 2.4 Msps a one-sample tick is 0.417 µs, and
/// ceiling each one to 1 µs expired a 100 ms dwell after ~42 ms of
/// audio. The same duration delivered as one tick or as
/// one-sample ticks must expire the dwell at the same point.
#[test]
fn countdown_is_exact_across_many_tiny_ticks() {
    const HIGH_RATE: u32 = 2_400_000;
    let dwell_samples = HIGH_RATE / 1000 * DEFAULT_DWELL_MS;
    let settle_samples = HIGH_RATE / 1000 * SETTLE_MS;

    let mut one_shot = Scanner::new();
    let mut tiny = Scanner::new();
    for s in [&mut one_shot, &mut tiny] {
        s.handle_event(ScannerEvent::ChannelsChanged(vec![
            ch("A", 146_520_000, 0),
            ch("B", 162_550_000, 0),
        ]));
        s.handle_event(ScannerEvent::SetEnabled(true));
        s.handle_event(tick_at(settle_samples, HIGH_RATE));
        assert_eq!(s.state(), ScannerState::Dwelling);
    }

    // All but one sample of the dwell: neither may advance.
    let commands = one_shot.handle_event(tick_at(dwell_samples - 1, HIGH_RATE));
    assert!(!has_retune(&commands), "one-shot: {commands:?}");
    for _ in 0..dwell_samples - 1 {
        let commands = tiny.handle_event(tick_at(1, HIGH_RATE));
        assert!(
            !has_retune(&commands),
            "tiny ticks advanced early: {commands:?}"
        );
    }
    // The last sample completes the dwell for both.
    assert!(has_retune(&one_shot.handle_event(tick_at(1, HIGH_RATE))));
    assert!(has_retune(&tiny.handle_event(tick_at(1, HIGH_RATE))));
}

/// CR round 3 on PR #798 — the carry is in sample·µs units of the
/// rate that produced it and must be discarded on a rate change:
/// 3 samples at 48 kHz leave a 0.5 µs carry, and one sample at
/// 30 kHz is 33.33 µs — 33 without the stale carry, 34 with it.
#[test]
fn tick_carry_is_discarded_on_a_sample_rate_change() {
    let mut s = Scanner::new();
    let rate_48k = NonZeroU32::new(48_000).expect("rate > 0");
    let rate_30k = NonZeroU32::new(30_000).expect("rate > 0");
    assert_eq!(s.tick_elapsed_us(3, rate_48k), 62);
    assert_eq!(s.tick_carry, 24_000, "0.5 µs carry in sample·µs units");
    assert_eq!(s.tick_elapsed_us(1, rate_30k), 33);
    // Same rate: the carry is honoured (33.33 + 0.33 carry → 33, then 34).
    assert_eq!(s.tick_elapsed_us(1, rate_30k), 33);
    assert_eq!(s.tick_elapsed_us(1, rate_30k), 34);
}

/// CR round 4 on PR #798 — the settle-expiry block's overshoot is
/// post-settle audio and counts toward confirming a latched
/// carrier: one 200 ms tick (30 ms settle + 170 ms, beyond the
/// 100 ms confirmation) makes the Listening genuine, so a close
/// hangs instead of resuming the dwell.
#[test]
fn settle_overshoot_counts_toward_provisional_confirmation() {
    let mut s = Scanner::new();
    s.handle_event(ScannerEvent::ChannelsChanged(vec![
        ch("A", 146_520_000, 0),
        ch("B", 162_550_000, 0),
    ]));
    s.handle_event(ScannerEvent::SetEnabled(true));
    s.handle_event(tick(TICK_IN_SETTLE));
    s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Open));
    s.handle_event(tick(RATE / 5)); // 200 ms
    assert_eq!(s.state(), ScannerState::Listening);

    let commands = s.handle_event(ScannerEvent::SquelchEdge(SquelchState::Closed));
    assert_eq!(s.state(), ScannerState::Hanging, "{commands:?}");
}
