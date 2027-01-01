use super::*;
use crate::cluster::{ScanCluster, tests::nfm};

mod reasons;
mod replies;

const RATE: f64 = 200_000.0;
const SNR: VoiceSquelchMode = VoiceSquelchMode::Snr { threshold_db: 6.0 };
const OPEN: GateReport = GateReport {
    index: 0,
    carrier: Carrier::Open,
    ctcss: CtcssMode::Off,
    voice: VoiceSquelchMode::Off,
    audio_open: true,
    tone_pending: false,
};
const CLOSED: GateReport = GateReport {
    carrier: Carrier::Closed,
    ..OPEN
};
const PRIORITY: GateReport = GateReport { index: 1, ..OPEN };

fn window(indices: &[usize]) -> ScanCluster {
    ScanCluster {
        channel_indices: indices.to_vec(),
        center_hz: 146_000_000,
        center_range_hz: 146_000_000..=146_000_000,
    }
}

fn channel(priority: u8) -> ScannerChannel {
    ScannerChannel {
        priority,
        hang_ms: 50,
        dwell_ms: 300,
        ..nfm(146_025_000)
    }
}

fn for_window(
    channels: &[ScannerChannel],
    cluster: &ScanCluster,
    rate: f64,
    voice: VoiceSquelchMode,
) -> Result<ClusterSelector, SelectionError> {
    let detector =
        ClusterDetector::new(channels, cluster, cluster.center_hz, rate).expect("valid detector");
    ClusterSelector::new(channels, &detector, voice)
}

fn selector(priorities: &[u8]) -> ClusterSelector {
    let channels: Vec<_> = priorities.iter().copied().map(channel).collect();
    let cluster = window(&(0..channels.len()).collect::<Vec<_>>());
    for_window(&channels, &cluster, RATE, VoiceSquelchMode::Off).expect("valid snapshot")
}

fn frame<const N: usize>(
    selector: &mut ClusterSelector,
    ms: u64,
    candidates: [bool; N],
    gate: Option<GateReport>,
) -> Selection {
    let activity: [_; N] = std::array::from_fn(|channel_index| ChannelActivity {
        channel_index,
        candidate: candidates[channel_index],
    });
    selector
        .update(ms * 200, &activity, gate)
        .expect("valid frame")
}

#[test]
fn idle_selector_cannot_authorize_buffered_audio() {
    let mut s = selector(&[0]);
    assert_eq!(s.verify_onset(0, OPEN, true), None);
    assert_eq!(s.selection(), Selection::default());
}

#[test]
fn full_buffer_cannot_bypass_settling() {
    let mut s = selector(&[0]);
    let pending = frame(&mut s, 10, [true], None);
    assert_eq!(pending.selected, Some(0));
    assert_eq!(frame(&mut s, 39, [true], Some(OPEN)), pending);
    assert_eq!(s.verify_onset(0, OPEN, true), None);
    assert_eq!(s.selection().owner, None);
    assert_eq!(s.selection().audible, None);
    // The early request also leaves standard provisional verification intact.
    assert_eq!(frame(&mut s, 139, [true], Some(OPEN)), pending);
    assert_eq!(frame(&mut s, 140, [true], Some(OPEN)).owner, Some(0));
}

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
fn rejects_invalid_snapshots_and_gate_settings() {
    let ch = channel(0);
    let detector =
        ClusterDetector::new(&[ch.clone(), ch.clone()], &window(&[1]), 146_000_000, RATE)
            .expect("valid detector");
    assert!(matches!(
        ClusterSelector::new(std::slice::from_ref(&ch), &detector, SNR),
        Err(SelectionError::InvalidMembership)
    ));
    for bad in [
        ScannerChannel {
            demod_mode: DemodMode::Am,
            ..channel(0)
        },
        ScannerChannel {
            bandwidth: f64::NAN,
            ..channel(0)
        },
        ScannerChannel {
            ctcss: Some(CtcssMode::Tone(101.0)),
            ..channel(0)
        },
        ScannerChannel {
            voice_squelch: Some(VoiceSquelchMode::Snr {
                threshold_db: f32::NAN,
            }),
            ..channel(0)
        },
    ] {
        assert!(matches!(
            ClusterSelector::new(&[ch.clone(), bad], &detector, SNR),
            Err(SelectionError::InvalidChannel { index: 1 })
        ));
    }
}

#[test]
fn sparse_bookmarks_use_original_indices_and_stale_frames_are_atomic() {
    let channels = [channel(0), channel(0), channel(1), channel(9)];
    let mut s =
        for_window(&channels, &window(&[1, 2, 3]), RATE, VoiceSquelchMode::Off).expect("sparse");
    let mut activity = [1, 2, 3].map(|channel_index| ChannelActivity {
        channel_index,
        candidate: true,
    });
    let first = s.update(200, &activity, None).expect("first");
    assert_eq!(first.selected, Some(2));
    assert_eq!(first.owner, None);
    assert_eq!(
        s.update(200, &activity, None),
        Err(SelectionError::StaleFrame)
    );
    assert_eq!(
        s.update(100, &activity, None),
        Err(SelectionError::StaleFrame)
    );
    assert_eq!(
        s.update(10_000, &activity[..2], None),
        Err(SelectionError::InvalidMembership)
    );
    activity.swap(1, 2);
    assert_eq!(
        s.update(10_000, &activity, None),
        Err(SelectionError::InvalidMembership)
    );
    activity.swap(1, 2);
    assert_eq!(
        s.update(10_000, &activity, Some(PRIORITY)),
        Err(SelectionError::WrongPath)
    );
    assert_eq!(s.selection(), first);
    let accepted = s
        .update(10_000, &activity, Some(GateReport { index: 2, ..OPEN }))
        .expect("corrected");
    assert_eq!(accepted.audible, Some(2));
}

#[test]
fn longest_dwell_rounds_up_at_fractional_rates_and_repeats_without_retuning() {
    let channels = [
        channel(0),
        ScannerChannel {
            dwell_ms: 500,
            ..channel(1)
        },
    ];
    let mut s = for_window(&channels, &window(&[0, 1]), RATE + 0.5, SNR).expect("fractional rate");
    let quiet = [0, 1].map(|channel_index| ChannelActivity {
        channel_index,
        candidate: false,
    });
    for end in [100_001, 200_002, 300_003] {
        assert_eq!(s.update(end - 1, &quiet, None), Ok(Selection::default()));
        assert!(s.update(end, &quiet, None).expect("end").advance);
    }
}

#[test]
fn disabled_gates_only_dwell_even_if_disabled_during_a_probe() {
    let mut s = selector(&[0]);
    assert_eq!(frame(&mut s, 5, [true], None).selected, Some(0));
    let disabled = GateReport {
        carrier: Carrier::Disabled,
        ..OPEN
    };
    assert_eq!(
        frame(&mut s, 15, [true], Some(disabled)),
        Selection::default()
    );
    assert!(frame(&mut s, 300, [true], None).advance);
    s.reset();
    assert_eq!(frame(&mut s, 100, [true], None), Selection::default());
    s.set_squelch_active(true);
    assert_eq!(frame(&mut s, 110, [true], None).selected, Some(0));
    assert_eq!(frame(&mut s, 150, [true], Some(OPEN)).audible, Some(0));
    s.set_squelch_active(false);
    assert_eq!(frame(&mut s, 160, [true], None), Selection::default());
    assert!(frame(&mut s, 450, [true], None).advance);
}

#[test]
fn settle_carrier_is_provisional_across_missing_reports() {
    let mut s = selector(&[0]);
    frame(&mut s, 10, [true], None);
    for (ms, gate) in [
        (20, Some(OPEN)),
        (40, Some(OPEN)),
        (50, None),
        (139, Some(OPEN)),
    ] {
        let tentative = frame(&mut s, ms, [true], gate);
        assert_eq!(tentative.owner, None);
        assert_eq!(tentative.audible, None);
    }
    assert_eq!(frame(&mut s, 140, [true], Some(OPEN)).audible, Some(0));
    s.reset();
    frame(&mut s, 10, [true], None);
    frame(&mut s, 20, [true], Some(OPEN));
    assert_eq!(frame(&mut s, 30, [true], Some(CLOSED)).owner, None);
    assert_eq!(frame(&mut s, 50, [true], Some(OPEN)).audible, Some(0));
}

#[test]
fn verifies_live_gate_configuration_including_inherited_voice() {
    let mut ch = channel(0);
    ch.ctcss = Some(CtcssMode::Tone(100.0));
    let mut s = for_window(&[ch], &window(&[0]), RATE, SNR).expect("tone");
    let right = GateReport {
        ctcss: CtcssMode::Tone(100.0),
        voice: SNR,
        ..OPEN
    };
    frame(&mut s, 10, [true], None);
    for (ms, gate) in [
        (
            1300,
            GateReport {
                ctcss: CtcssMode::Off,
                ..right
            },
        ),
        (
            1310,
            GateReport {
                voice: VoiceSquelchMode::Off,
                ..right
            },
        ),
        (
            1320,
            GateReport {
                audio_open: false,
                ..right
            },
        ),
        (
            1330,
            GateReport {
                carrier: Carrier::Closed,
                ..right
            },
        ),
    ] {
        assert_eq!(frame(&mut s, ms, [true], Some(gate)).owner, None);
    }
    assert_eq!(frame(&mut s, 1340, [true], Some(right)).audible, Some(0));
}

#[test]
fn only_a_tone_reply_still_pending_at_hang_expiry_can_finish_confirming() {
    let mut ch = channel(0);
    ch.ctcss = Some(CtcssMode::Tone(118.8));
    let mut s = for_window(&[ch], &window(&[0]), RATE, VoiceSquelchMode::Off).expect("tone");
    let call = GateReport {
        ctcss: CtcssMode::Tone(118.8),
        ..OPEN
    };
    let pending = GateReport {
        tone_pending: true,
        audio_open: false,
        ..call
    };
    let quiet = GateReport {
        carrier: Carrier::Closed,
        ..call
    };
    for active in [true, false] {
        s.reset();
        frame(&mut s, 10, [true], None);
        assert_eq!(frame(&mut s, 1300, [true], Some(call)).audible, Some(0));
        frame(&mut s, 1310, [false], Some(quiet));
        frame(&mut s, 1320, [true], Some(pending));
        frame(&mut s, 1330, [false], Some(quiet));
        if active {
            frame(&mut s, 1350, [true], Some(pending));
        }
        let at_deadline = frame(&mut s, 1360, [true], Some(pending));
        assert_eq!(at_deadline.hanging, active);
        assert_eq!(at_deadline.audible, None);
        if active {
            let deadline = 1320 + u64::from(CTCSS_PROBE_MS);
            assert!(frame(&mut s, deadline - 1, [true], Some(pending)).hanging);
            assert!(frame(&mut s, deadline, [true], Some(pending)).advance);
        } else {
            assert!(at_deadline.advance);
        }
    }
}

#[test]
fn bounded_probes_give_every_nominee_a_turn_and_require_release_before_retry() {
    let mut s = selector(&[0, 1]);
    let both = [true, true];
    assert_eq!(frame(&mut s, 10, both, None).selected, Some(1));
    assert_eq!(frame(&mut s, 760, both, None).selected, Some(0));
    let late = frame(&mut s, 1511, both, Some(OPEN));
    assert!(late.advance);
    assert_eq!(late.owner, None);
    assert!(frame(&mut s, 1811, both, None).advance);
    assert_eq!(frame(&mut s, 1821, [false, true], None).selected, None);
    assert_eq!(frame(&mut s, 1831, both, None).selected, Some(0));
}

#[test]
fn chattering_candidate_cannot_repeat_in_the_same_idle_dwell() {
    let mut s = selector(&[0, 1]);
    frame(&mut s, 10, [false, true], None);
    let lost = frame(&mut s, 60, [false, false], Some(PRIORITY));
    assert_eq!(lost, Selection::default());
    assert_eq!(frame(&mut s, 70, [false, true], None).selected, None);
    assert!(frame(&mut s, 300, [false, true], None).advance);
    assert_eq!(frame(&mut s, 310, [false, true], None).selected, Some(1));
}

#[test]
fn confirmed_call_follows_live_gates_and_its_own_hang_time() {
    let mut s = selector(&[0, 1]);
    frame(&mut s, 10, [true, false], None);
    frame(&mut s, 50, [true, false], Some(OPEN));
    assert_eq!(frame(&mut s, 60, [false, true], Some(OPEN)).owner, Some(0));
    let hanging = frame(&mut s, 70, [false, true], Some(CLOSED));
    assert_eq!(hanging.owner, Some(0));
    assert_eq!(hanging.audible, None);
    assert_eq!(
        frame(&mut s, 119, [true, true], Some(OPEN)).audible,
        Some(0)
    );
    assert_eq!(frame(&mut s, 120, [false, true], Some(CLOSED)), hanging);
    assert_eq!(frame(&mut s, 169, [false, true], Some(CLOSED)), hanging);
    let next = frame(&mut s, 170, [false, true], Some(CLOSED));
    assert_eq!(next.selected, Some(1));
    assert_eq!(next.owner, None);
    assert_eq!(next.audible, None);
}

#[test]
fn zero_hang_ends_immediately_even_before_the_longest_idle_dwell() {
    let mut ch = channel(0);
    ch.hang_ms = 0;
    let mut s = for_window(&[ch], &window(&[0]), RATE, VoiceSquelchMode::Off).expect("no hang");
    frame(&mut s, 10, [true], None);
    frame(&mut s, 50, [true], Some(OPEN));
    let expired = frame(&mut s, 60, [true], Some(CLOSED));
    assert!(expired.advance);
    assert_eq!(expired.owner, None);
    assert_eq!(frame(&mut s, 70, [true], None), Selection::default());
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
fn no_fresh_gate_mutes_without_starting_or_restarting_hang() {
    let mut s = selector(&[0]);
    frame(&mut s, 10, [true], None);
    frame(&mut s, 50, [true], Some(OPEN));
    // No close edge. The call survives missing reports beyond the hang time.
    for ms in [60, 200] {
        let waiting = frame(&mut s, ms, [false], None);
        assert_eq!(waiting.owner, Some(0));
        assert_eq!(waiting.audible, None);
    }
    assert_eq!(frame(&mut s, 210, [true], Some(OPEN)).audible, Some(0));
    // A real close starts the countdown. No later block can restart it.
    let hanging = frame(&mut s, 220, [false], Some(CLOSED));
    assert_eq!(frame(&mut s, 260, [false], None), hanging);
    assert!(frame(&mut s, 270, [false], None).advance);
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
