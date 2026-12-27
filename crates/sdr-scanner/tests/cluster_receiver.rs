//! Settled wideband IQ through the complete single-speaker receiver.

mod common;
#[path = "cluster_receiver/onset.rs"]
mod onset;
use common::{CENTER, channel};
use sdr_radio::af_chain::CtcssMode;
use sdr_scanner::ScannerChannel;
use sdr_scanner::cluster::{
    ClusterConfig, ClusterLimits, ClusterReceiver, ClusterSquelch, ReceiveError, Selection,
    plan_clusters,
};
use sdr_types::{Complex, Stereo};
use std::f64::consts::TAU;

const RATE: u32 = 200_000;
const AUDIO_RATE: u32 = 48_000;
const MS: usize = RATE as usize / 1_000;
const LOWER: i16 = -18_750;
const UPPER: i16 = 18_750;
const LOWER_AUDIO: f64 = 700.0;
const UPPER_AUDIO: f64 = 1_900.0;
const MANUAL: ClusterSquelch = ClusterSquelch::Manual(-40.0);
const CHUNKS: &[usize] = &[1, 997, 8_191, 33, 2_003, 511];

fn receiver(channels: &[ScannerChannel], squelch: ClusterSquelch) -> ClusterReceiver {
    receiver_at(channels, squelch, RATE)
}

fn receiver_at(channels: &[ScannerChannel], squelch: ClusterSquelch, rate: u32) -> ClusterReceiver {
    let limits = ClusterLimits {
        capture_rate_hz: rate,
        vfo_span_hz: rate,
        edge_guard_hz: 10_000,
        min_center_hz: CENTER,
        max_center_hz: CENTER,
    };
    let plan = plan_clusters(channels, limits).expect("fixed capture");
    assert_eq!(plan.len(), 1);
    let config = ClusterConfig {
        squelch,
        priority_interruption: true,
        ..ClusterConfig::default()
    };
    ClusterReceiver::new(channels, &plan[0], CENTER, f64::from(rate), config).expect("receiver")
}

#[allow(clippy::cast_possible_truncation, reason = "unit amplitude IQ")]
fn mix(iq: &mut [Complex], offset: i16, audio: f64, tone: f64) {
    mix_at(iq, offset, audio, tone, RATE);
}

#[allow(clippy::cast_possible_truncation, reason = "unit amplitude IQ")]
fn mix_at(iq: &mut [Complex], offset: i16, audio: f64, tone: f64, rate: u32) {
    // Integrate a 1.5 kHz voice deviation and 350 Hz CTCSS deviation directly.
    for (sample, n) in iq.iter_mut().zip(0_u32..) {
        let t = TAU * f64::from(n) / f64::from(rate);
        let phase = f64::from(offset) * t
            - (1_500.0 / audio) * (audio * t).cos()
            - (350.0 / tone) * (tone * t).cos();
        let (q, i) = phase.sin_cos();
        *sample += Complex::new(i as f32, q as f32) * 0.4;
    }
}

#[derive(PartialEq)]
struct Frame {
    end: u64,
    selection: Selection,
    audible: Option<usize>,
    audio: Vec<Stereo>,
}

fn replay(rx: &mut ClusterReceiver, mut iq: &[Complex], chunks: &[usize]) -> Vec<Frame> {
    let mut frames = Vec::new();
    let mut prior = None;
    let mut emitted = 0_u64;
    for &size in chunks.iter().cycle() {
        if iq.is_empty() {
            break;
        }
        let (input, rest) = iq.split_at(size.min(iq.len()));
        iq = rest;
        rx.push(input, |block| {
            // At 200 kHz each full 10 ms interval produces exactly 480 samples,
            // including muted intervals and the transition to a different VFO.
            emitted += block.audio.len() as u64;
            assert_eq!(
                emitted,
                block.end_sample * u64::from(AUDIO_RATE) / u64::from(RATE)
            );
            // These cases use standard verification (see onset.rs for
            // fresh calls). Keep both transition intervals silent.
            let next = block.selection.audible;
            let routed = next.filter(|&index| Some(index) == prior);
            assert_eq!(block.audible, routed, "at sample {}", block.end_sample);
            if let Some(index) = routed {
                assert_eq!(block.selection.owner, Some(index));
                assert_eq!(block.selection.selected, Some(index));
            } else {
                assert!(block.audio.iter().all(|s| *s == Stereo::default()));
            }
            prior = next;
            frames.push(Frame {
                end: block.end_sample,
                selection: block.selection,
                audible: block.audible,
                audio: block.audio.to_vec(),
            });
        })
        .expect("contiguous IQ");
    }
    assert!(frames.len() > 1 && frames.windows(2).all(|pair| pair[1].end > pair[0].end));
    frames
}

fn magnitude(audio: &[Stereo], frequency: f64) -> f64 {
    let step = TAU * frequency / f64::from(AUDIO_RATE);
    let (mut i, mut q) = (0.0, 0.0);
    for (sample, n) in audio.iter().zip(0_u32..) {
        let (sin, cos) = (step * f64::from(n)).sin_cos();
        i += f64::from(sample.l) * cos;
        q += f64::from(sample.l) * sin;
    }
    i.hypot(q)
}

fn assert_voice(frames: &[Frame], index: usize, wanted: f64, neighbor: f64) {
    const WINDOW: usize = 4_800;
    let audio: Vec<_> = frames
        .iter()
        .filter(|frame| frame.audible == Some(index))
        .flat_map(|frame| frame.audio.iter().copied())
        .collect();
    // Measure both ends so an interrupted call has to resume on the right sideband.
    assert!(audio.len() >= 2 * WINDOW);
    for part in [&audio[..WINDOW], &audio[audio.len() - WINDOW..]] {
        let signal = magnitude(part, wanted);
        let leakage = magnitude(part, neighbor);
        assert!(
            signal > 1.0 && signal > 10.0 * leakage,
            "{index}: {signal} vs {leakage}"
        );
    }
}

fn pair() -> [ScannerChannel; 2] {
    let mut priority = channel("priority", UPPER);
    priority.priority = 1;
    priority.hang_ms = 50;
    [priority, channel("normal", LOWER)]
}

#[test]
fn opposite_offsets_keep_their_audio_across_interruptions_and_input_boundaries() {
    let mut iq = vec![Complex::default(); 1_400 * MS];
    mix(&mut iq, LOWER, LOWER_AUDIO, 100.0);
    mix(&mut iq[400 * MS..900 * MS], UPPER, UPPER_AUDIO, 100.0);
    let mut rx = receiver(&pair(), MANUAL);
    let single = replay(&mut rx, &iq, &[iq.len()]);
    let mut heard: Vec<_> = single.iter().filter_map(|frame| frame.audible).collect();
    heard.dedup();
    assert_eq!(heard, [1, 0, 1]);
    assert_voice(&single, 0, UPPER_AUDIO, LOWER_AUDIO);
    assert_voice(&single, 1, LOWER_AUDIO, UPPER_AUDIO);

    // Reset while listening and with a partial detector stride buffered.
    rx.reset();
    let split = replay(&mut rx, &iq, CHUNKS);
    assert_eq!(single.len(), split.len());
    for (a, b) in single.iter().zip(&split) {
        assert!(a == b, "output differs at sample {}", a.end);
    }
}

#[test]
fn invalid_iq_between_fft_frames_resets_the_path_and_discards_partial_input() {
    // At 200 kHz the detector reads 1,024 of each 2,000 IQ samples. Leave
    // seven samples of the skipped region buffered while audio is live.
    let mut iq = vec![Complex::default(); 510 * MS + 1_024];
    mix(&mut iq, LOWER, LOWER_AUDIO, 100.0);
    let (clean, corrupt) = iq.split_at_mut(500 * MS + 1_024 + 7);
    let mut rx = receiver(&[channel("live", LOWER)], MANUAL);
    let before = replay(&mut rx, clean, CHUNKS);
    let last = before.last().expect("live interval");
    assert_eq!(last.audible, Some(0));
    assert_eq!(last.end + 7, clean.len() as u64);

    corrupt[0].im = f32::NAN;
    let mut callbacks = 0;
    let result = rx.push(corrupt, |_| callbacks += 1);
    assert!(matches!(result, Err(ReceiveError::InvalidSamples)));
    assert_eq!(callbacks, 0);

    // The receiver must recover without the caller issuing a separate reset.
    let after = replay(&mut rx, clean, CHUNKS);
    assert!(before == after, "clock, gates or audio survived the error");
}

#[test]
fn wrong_tone_priority_probe_cannot_leak_into_the_held_call() {
    let mut channels = pair();
    channels[0].ctcss = Some(CtcssMode::Tone(100.0));
    let mut iq = vec![Complex::default(); 2_700 * MS];
    mix(&mut iq, LOWER, LOWER_AUDIO, 100.0);
    mix(&mut iq[400 * MS..], UPPER, UPPER_AUDIO, 123.0);
    let frames = replay(&mut receiver(&channels, MANUAL), &iq, CHUNKS);
    assert!(
        frames.iter().any(|frame| {
            frame.selection.selected == Some(0) && frame.selection.owner == Some(1)
        })
    );
    assert!(frames.iter().all(|frame| frame.selection.owner != Some(0)));
    assert_eq!(frames.last().expect("returned").audible, Some(1));
    assert_voice(&frames, 1, LOWER_AUDIO, UPPER_AUDIO);
}

#[test]
fn a_new_carrier_during_hang_cannot_reuse_the_previous_call_tone() {
    let mut ch = channel("shared", LOWER);
    ch.ctcss = Some(CtcssMode::Tone(100.0));
    let mut iq = vec![Complex::default(); 2_200 * MS];
    mix(&mut iq[..1_500 * MS], LOWER, LOWER_AUDIO, 100.0);
    mix(&mut iq[1_600 * MS..], LOWER, UPPER_AUDIO, 123.0);
    let frames = replay(&mut receiver(&[ch], MANUAL), &iq, CHUNKS);
    assert_voice(&frames, 0, LOWER_AUDIO, UPPER_AUDIO);
    assert!(frames.last().expect("second carrier").end > 2_100 * MS as u64);
    let during_hang = frames.iter().filter(|frame| frame.end >= 1_600 * MS as u64);
    for frame in during_hang {
        assert_eq!(frame.selection.owner, Some(0));
        assert_eq!(frame.audible, None, "stale tone at sample {}", frame.end);
    }
}

#[test]
fn silence_and_disabled_squelch_advance_without_opening_a_path() {
    let channels = [channel("idle", LOWER)];
    let silence = vec![Complex::default(); 500 * MS];
    let mut signal = silence.clone();
    mix(&mut signal, LOWER, LOWER_AUDIO, 100.0);
    for (squelch, iq) in [(MANUAL, &silence), (ClusterSquelch::Disabled, &signal)] {
        let frames = replay(&mut receiver(&channels, squelch), iq, CHUNKS);
        assert!(
            frames
                .iter()
                .all(|frame| frame.selection.selected.is_none())
        );
        assert!(frames.iter().any(|frame| frame.selection.advance));
    }
}

#[test]
fn airspy_handoff_reconciles_fractional_frames_at_the_first_silent_interval() {
    const AIRSPY_RATE: u32 = 2_500_000;
    const PER_MS: usize = AIRSPY_RATE as usize / 1_000;
    let mut iq = vec![Complex::default(); 650 * PER_MS];
    mix_at(&mut iq, LOWER, LOWER_AUDIO, 100.0, AIRSPY_RATE);
    // Interrupt just as the IF decimator defers a sample to the next block.
    mix_at(
        &mut iq[370 * PER_MS..],
        UPPER,
        UPPER_AUDIO,
        100.0,
        AIRSPY_RATE,
    );
    let mut rx = receiver_at(&pair(), MANUAL, AIRSPY_RATE);
    let mut emitted = 0_u64;
    let mut changes = Vec::new();
    rx.push(&iq, |block| {
        emitted += block.audio.len() as u64;
        let expected = block.end_sample * u64::from(AUDIO_RATE) / u64::from(AIRSPY_RATE);
        if block.audible.is_none() {
            assert_eq!(emitted, expected, "silent interval at {}", block.end_sample);
        } else {
            assert!(emitted.abs_diff(expected) <= 1);
        }
        if changes.last() != Some(&block.audible) {
            changes.push(block.audible);
        }
    })
    .expect("continuous Airspy IQ across the priority handoff");
    assert_eq!(changes, [None, Some(1), None, Some(0)]);
}
