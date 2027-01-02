//! Check the chronology and contents of a short, verified call.
use super::*;
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_scanner::cluster::AutoStart;

const START: usize = 80 * MS;
const FIRST_LOOK: usize = 1_024;
const PACKED_STEP: i16 = 12_500;
const PARTIAL_START: usize = 65 * MS;

fn burst(duration_ms: usize) -> Vec<Complex> {
    burst_at(START, duration_ms)
}

fn burst_at(start: usize, duration_ms: usize) -> Vec<Complex> {
    let mut iq = vec![Complex::default(); 300 * MS];
    mix(
        &mut iq[start..start + duration_ms * MS],
        LOWER,
        LOWER_AUDIO,
        100.0,
    );
    iq
}

fn receive(rx: &mut ClusterReceiver, mut iq: &[Complex], chunks: &[usize]) -> Vec<Frame> {
    let mut out = Vec::new();
    let mut frames = 0;
    for &size in chunks.iter().cycle() {
        if iq.is_empty() {
            break;
        }
        let (head, tail) = iq.split_at(size.min(iq.len()));
        rx.push(head, |block| {
            frames += block.audio.len() as u64;
            assert_eq!(
                frames,
                block.end_sample * u64::from(AUDIO_RATE) / u64::from(RATE)
            );
            if block.audible.is_none() {
                assert!(block.audio.iter().all(|s| *s == Stereo::default()));
            } else {
                assert_eq!(block.selection.owner, block.audible);
                assert_eq!(block.selection.selected, block.audible);
            }
            out.push(Frame {
                end: block.end_sample,
                selection: block.selection,
                audible: block.audible,
                audio: block.audio.to_vec(),
            });
        })
        .expect("valid receiver input");
        iq = tail;
    }
    out
}

#[test]
fn quiet_then_a_short_call_preserves_the_opening_at_any_input_chunk_size() {
    let mut rx = receiver(&[channel("lower", LOWER)], MANUAL);
    let iq = burst(70);
    let single = receive(&mut rx, &iq, &[iq.len()]);
    rx.reset();
    assert!(single == receive(&mut rx, &iq, CHUNKS));
    let pcm: Vec<_> = single
        .iter()
        .filter(|f| f.audible == Some(0))
        .flat_map(|f| f.audio.iter().copied())
        .collect();
    // Check both the saved opening and the live tail for the wanted modulation.
    let window = 20 * 48;
    assert!(pcm.len() >= 2 * window);
    for part in [&pcm[..window], &pcm[pcm.len() - window..]] {
        assert!(magnitude(part, LOWER_AUDIO) > 10.0 * magnitude(part, UPPER_AUDIO));
    }
}

#[test]
fn losing_power_during_verification_releases_only_silence() {
    for duration in [20, 30, 40, 50] {
        let mut rx = receiver(&[channel("lower", LOWER)], MANUAL);
        let out = receive(&mut rx, &burst(duration), CHUNKS);
        assert!(
            out.iter()
                .all(|f| f.selection.owner.is_none() && f.audible.is_none()),
            "{duration} ms"
        );
        assert_eq!(
            out.last().expect("silence").end,
            (FIRST_LOOK + 290 * MS) as u64
        );
    }
}

#[test]
fn cold_start_auto_and_restricted_gates_cannot_use_fast_confirmation() {
    let ch = channel("lower", LOWER);
    let mut tone = ch.clone();
    tone.ctcss = Some(CtcssMode::Tone(123.0));
    let mut voice = ch.clone();
    voice.voice_squelch = Some(VoiceSquelchMode::Snr { threshold_db: 6.0 });
    for (profile, threshold, cold_start) in [
        (ch.clone(), MANUAL, true),
        (ch.clone(), ClusterSquelch::Auto(AutoStart::Settle), false),
        (ch, ClusterSquelch::Manual(-1.0), false),
        (tone, MANUAL, false),
        (voice, MANUAL, false),
    ] {
        for packed in [false, true] {
            let mut channels = vec![profile.clone()];
            let onset = if packed {
                channels.push(channel("neighbor", LOWER - PACKED_STEP));
                PARTIAL_START
            } else {
                START
            };
            let mut rx = receiver(&channels, threshold);
            let iq = burst_at(onset, 70);
            let input = if cold_start { &iq[onset..] } else { &iq[..] };
            let out = receive(&mut rx, input, CHUNKS);
            assert!(
                out.iter()
                    .all(|f| f.selection.owner.is_none() && f.audible.is_none())
            );
        }
    }
}

#[test]
fn reset_or_corrupt_input_drops_all_pending_audio_and_clock_history() {
    let channels = [channel("lower", LOWER)];
    for corrupt in [false, true] {
        let mut rx = receiver(&channels, MANUAL);
        let iq = burst(70);
        let before = receive(&mut rx, &iq[..START + 50 * MS], CHUNKS);
        assert!(before.iter().all(|f| f.selection.owner.is_none()));
        assert!(before.last().expect("probe").end < (START + 30 * MS) as u64);
        if corrupt {
            let mut callbacks = 0;
            let result = rx.push(&[Complex::new(f32::NAN, 0.0)], |_| callbacks += 1);
            assert_eq!(callbacks, 0);
            assert!(matches!(result, Err(ReceiveError::InvalidSamples)));
        } else {
            rx.reset();
        }
        let next = receive(&mut rx, &iq, CHUNKS);
        assert!(next == receive(&mut receiver(&channels, MANUAL), &iq, CHUNKS));
    }
}

fn assert_standard_check(
    rx: &mut ClusterReceiver,
    iq: &[Complex],
    index: usize,
    previous: Option<usize>,
) -> u64 {
    let mut nominated = None;
    let mut confirmed = None;
    let mut heard = false;
    rx.push(iq, |block| {
        let selected = block.selection;
        if selected.selected != Some(index) {
            return;
        }
        let start = *nominated.get_or_insert(block.end_sample);
        if selected.owner != Some(index) {
            assert_eq!(selected.owner, previous);
            assert_eq!(block.audible, None);
        } else if confirmed.is_none() {
            // Standard provisional check covers 30 ms of settling and
            // 100 ms of sustained carrier. Even this interval stays muted.
            assert!(block.end_sample - start >= (130 * MS) as u64);
            assert_eq!(block.audible, None);
            confirmed = Some(block.end_sample);
        } else if block.audible == Some(index) {
            heard = true;
        }
        if block.audible.is_none() {
            assert!(block.audio.iter().all(|s| *s == Stereo::default()));
        }
    })
    .expect("valid IQ");
    assert!(heard);
    nominated.expect("carrier was nominated")
}

#[test]
fn existing_carrier_and_new_priority_both_keep_standard_verification() {
    let mut iq = vec![Complex::default(); 800 * MS];
    mix(&mut iq, LOWER, LOWER_AUDIO, 100.0);
    mix(&mut iq[400 * MS..], UPPER, UPPER_AUDIO, 100.0);
    let mut rx = receiver(&pair(), MANUAL);
    assert_standard_check(&mut rx, &iq, 1, None);
    rx.reset();
    assert_standard_check(&mut rx, &iq, 0, Some(1));
}

fn packed_receiver() -> ClusterReceiver {
    receiver(
        &[
            channel("wanted", LOWER),
            channel("neighbor", LOWER - PACKED_STEP),
        ],
        MANUAL,
    )
}

#[test]
fn packed_call_across_the_fft_boundary_keeps_audio_in_order() {
    // A 1,024-pair FFT ends at 65.12 ms. Move the attack to either side
    // and change voice frequency halfway through the call to check order.
    for start in [PARTIAL_START - MS, PARTIAL_START, PARTIAL_START + MS] {
        let mut iq = vec![Complex::default(); 250 * MS];
        let change = start + 35 * MS;
        mix(&mut iq[start..change], LOWER, LOWER_AUDIO, 100.0);
        mix(&mut iq[change..start + 70 * MS], LOWER, UPPER_AUDIO, 100.0);
        let mut rx = packed_receiver();
        let out = receive(&mut rx, &iq, CHUNKS);
        rx.reset();
        assert!(out == receive(&mut rx, &iq, &[iq.len()]));
        let pcm: Vec<_> = out
            .iter()
            .filter(|frame| frame.audible.is_some())
            .flat_map(|frame| {
                assert_eq!(frame.audible, Some(0));
                frame.audio.iter().copied()
            })
            .collect();
        let window = 10 * AUDIO_RATE as usize / 1_000;
        assert!(pcm.len() >= 4 * window, "start at pair {start}");
        let first = &pcm[..window];
        let last = &pcm[3 * window..4 * window];
        assert!(magnitude(first, LOWER_AUDIO) > 2.0 * magnitude(first, UPPER_AUDIO));
        assert!(magnitude(last, UPPER_AUDIO) > 2.0 * magnitude(last, LOWER_AUDIO));
    }
}

#[test]
fn sustained_edge_power_stays_silent_then_a_real_call_gets_standard_verification() {
    let mut rx = packed_receiver();
    let mut edge = vec![Complex::default(); 200 * MS];
    // Even after quiet, sustained power on the shared edge must not
    // qualify the following call for a shortened check.
    mix(
        &mut edge[START..],
        LOWER - PACKED_STEP / 2,
        LOWER_AUDIO,
        100.0,
    );
    let frames = receive(&mut rx, &edge, CHUNKS);
    assert!(
        frames
            .iter()
            .all(|frame| frame.selection.selected.is_none())
    );
    assert_standard_check(&mut rx, &burst_at(0, 300), 0, None);
}

#[test]
fn a_stream_boundary_discards_a_partial_leading_edge() {
    let mut rx = packed_receiver();
    // Discontinuity immediately after a partial leading frame. A carrier
    // already active on the new stream must start with no onset credit.
    let mut partial = vec![Complex::default(); FIRST_LOOK + 60 * MS];
    mix(&mut partial[PARTIAL_START..], LOWER, LOWER_AUDIO, 100.0);
    let before = receive(&mut rx, &partial, CHUNKS);
    assert!(
        before
            .iter()
            .all(|frame| frame.selection.selected.is_none())
    );
    rx.reset();
    assert_standard_check(&mut rx, &burst_at(0, 300), 0, None);
}

#[test]
fn narrow_neighbor_requires_a_long_fft_even_for_a_fresh_wide_call() {
    let mut narrow = channel("narrow", UPPER);
    narrow.bandwidth = 2_000.0;
    let mut rx = receiver(&[channel("lower", LOWER), narrow], MANUAL);
    let mut iq = vec![Complex::default(); 450 * MS];
    mix(&mut iq[START..], LOWER, LOWER_AUDIO, 100.0);
    let nomination = assert_standard_check(&mut rx, &iq, 0, None);
    // At 200 kS/s the narrow passband requires a 2,048-pair FFT.
    // Every boundary falls on that stride instead of the usual 2,000.
    assert!(nomination > START as u64);
    assert_eq!(nomination % 2_048, 0);
}
