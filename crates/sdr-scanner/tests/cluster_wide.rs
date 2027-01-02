//! One channel in a narrow window, as the decimation for NFM makes it, and
//! in one over the whole capture: it must be found as early and heard alike.

#[path = "cluster_wide/capture.rs"]
mod capture;
mod common;
#[path = "common/noise.rs"]
mod noise;
#[path = "common/signal.rs"]
mod signal;
use common::{CENTER, channel};
use sdr_pipeline::iq_frontend::{FftWindow, IqFrontend};
use sdr_scanner::cluster::{
    AutoStart, ClusterConfig, ClusterDetector, ClusterReceiver, ClusterSquelch, ScanCluster,
};
use sdr_types::{Complex, Stereo};
use std::f64::consts::TAU;

const CAPTURE: u32 = 2_500_000;
const MS: usize = CAPTURE as usize / 1_000;
const NARROW: u32 = 32;
const WIDE: u32 = 1;
const READ: usize = 16_384;
const FFT_SIZE: usize = 512;
const VOICE_HZ: f64 = 1_000.0;
const DEVIATION_HZ: f64 = 1_500.0;
/// In both windows, and clear of their centers.
const NEAR: i32 = 20_000;
/// Half of the filter of each channel here, which is 12.5 kHz wide.
const HALF_CHANNEL: i32 = 6_250;
/// The last channel that fits the wide window: its guards are a tenth of the
/// capture each.
const EDGE: i32 = 1_000_000 - HALF_CHANNEL;
const AUDIO_RATE: u32 = 48_000;
/// The audio that is measured, in whole periods of the voice.
const MEASURED_MS: usize = 100;
const MEASURED_FRAMES: usize = AUDIO_RATE as usize / 1_000 * MEASURED_MS;
const SAME_DB: f64 = 0.5;

fn noise(ms: usize, peak: f32) -> Vec<Complex> {
    let mut noise = noise::Noise::new(peak);
    (0..ms * MS).map(|_| noise.sample()).collect()
}

/// A call from `start_ms` on.
fn add_call(iq: &mut [Complex], start_ms: usize, offset: i32, amplitude: f32) {
    for (sample, n) in iq.iter_mut().zip(0_u32..).skip(start_ms * MS) {
        let t = TAU * f64::from(n) / f64::from(CAPTURE);
        let phase = f64::from(offset) * t - DEVIATION_HZ / VOICE_HZ * (VOICE_HZ * t).cos();
        *sample += signal::carrier(phase) * amplitude;
    }
}

/// What the scan gets of a capture at a decimation.
fn decimated(iq: &[Complex], ratio: u32) -> Vec<Complex> {
    let rate = f64::from(CAPTURE);
    let mut frontend =
        IqFrontend::new(rate, ratio, FFT_SIZE, FftWindow::Nuttall, true).expect("frontend");
    frontend.set_fft_enabled(false);
    let mut block = vec![Complex::default(); READ];
    let mut fft = vec![0.0; FFT_SIZE];
    let mut output = Vec::new();
    for read in iq.chunks(READ) {
        let (count, _) = frontend.process(read, &mut block, &mut fft).expect("IQ");
        output.extend_from_slice(&block[..count]);
    }
    output
}

fn rate(ratio: u32) -> f64 {
    f64::from(CAPTURE) / f64::from(ratio)
}

fn window(channels: usize) -> ScanCluster {
    ScanCluster {
        center_hz: CENTER,
        center_range_hz: CENTER..=CENTER,
        channel_indices: (0..channels).collect(),
    }
}

/// How many looks nominate each of the channels at `offsets`.
fn nominations(iq: &[Complex], ratio: u32, offsets: &[i32]) -> Vec<usize> {
    let channels: Vec<_> = offsets.iter().map(|&hz| channel("watched", hz)).collect();
    let mut detector =
        ClusterDetector::new(&channels, &window(channels.len()), CENTER, rate(ratio))
            .expect("references");
    let mut looks = vec![0; offsets.len()];
    let count = |_, activity: &[sdr_scanner::cluster::ChannelActivity]| {
        for (looks, channel) in looks.iter_mut().zip(activity) {
            *looks += usize::from(channel.candidate);
        }
    };
    detector.push(&decimated(iq, ratio), count).expect("IQ");
    looks
}

struct Heard {
    /// Of the audible intervals, in dB.
    level: f64,
    /// Of the voice alone, as its amplitude.
    voice: f64,
    intervals: u32,
}

/// What a receiver makes of a capture.
struct Output {
    /// Of each audible interval.
    powers: Vec<f64>,
    /// Of the audible intervals.
    audio: Vec<Stereo>,
    /// No interval at all had a sample that is not zero.
    silent: bool,
}

fn receive(iq: &[Complex], ratio: u32, offset: i32, squelch: ClusterSquelch) -> Output {
    let channels = [channel("call", offset)];
    let config = ClusterConfig {
        squelch,
        ..ClusterConfig::default()
    };
    let mut receiver =
        ClusterReceiver::new(&channels, &window(1), CENTER, rate(ratio), config).expect("receiver");
    let mut output = Output {
        powers: Vec::new(),
        audio: Vec::new(),
        silent: true,
    };
    receiver
        .push(&decimated(iq, ratio), |block| {
            output.silent &= block.audio.iter().all(|s| *s == Stereo::default());
            if block.audible.is_some() {
                output.powers.extend(block.if_power.map(f64::from));
                output.audio.extend_from_slice(block.audio);
            }
        })
        .expect("IQ");
    output
}

/// None if there is too little audio to measure, which is not yet silence.
fn hear(iq: &[Complex], ratio: u32, offset: i32, squelch: ClusterSquelch) -> Option<Heard> {
    let Output { powers, audio, .. } = receive(iq, ratio, offset, squelch);
    let intervals = u32::try_from(powers.len()).expect("a short capture");
    // None of the beginning.
    let audio = audio.get(audio.len().checked_sub(MEASURED_FRAMES)?..)?;
    let (mut re, mut im) = (0.0, 0.0);
    for (sample, n) in audio.iter().zip(0_u32..) {
        let (sin, cos) = (TAU * VOICE_HZ * f64::from(n) / f64::from(AUDIO_RATE)).sin_cos();
        re += f64::from(sample.l) * cos;
        im += f64::from(sample.l) * sin;
    }
    Some(Heard {
        level: 10.0 * (powers.iter().sum::<f64>() / f64::from(intervals)).log10(),
        voice: re.hypot(im),
        intervals,
    })
}

fn assert_alike(one: &Heard, other: &Heard) {
    assert!((one.level - other.level).abs() < SAME_DB);
    assert!((20.0 * (one.voice / other.voice).log10()).abs() < SAME_DB);
    assert!(one.intervals.abs_diff(other.intervals) <= 2);
}

#[test]
fn a_channel_has_the_same_level_and_sound_in_a_narrow_and_a_wide_window() {
    const AMPLITUDE: f32 = 0.05;
    let level = 20.0 * f64::from(AMPLITUDE).log10();
    let call = |offset| {
        let mut iq = noise(700, 0.002);
        add_call(&mut iq, 0, offset, AMPLITUDE);
        (offset, iq)
    };
    let (near, edges) = (call(NEAR).1, [EDGE, -EDGE].map(call));
    for squelch in [
        ClusterSquelch::Manual(-40.0),
        ClusterSquelch::Auto(AutoStart::Settle),
    ] {
        let narrow = hear(&near, NARROW, NEAR, squelch).expect("audible in the narrow window");
        let wide = hear(&near, WIDE, NEAR, squelch).expect("audible in the wide window");
        assert_alike(&narrow, &wide);
        // The level of a call of this amplitude, whatever its place.
        assert!((wide.level - level).abs() < SAME_DB);
        for (offset, iq) in &edges {
            let edge = hear(iq, WIDE, *offset, squelch).expect("audible at the edge");
            assert_alike(&narrow, &edge);
        }
    }
}

/// A call half a decibel above the threshold opens the gate, and one half a
/// decibel below does not.
#[test]
fn a_manual_threshold_means_the_same_in_a_narrow_and_a_wide_window() {
    const AMPLITUDE: f32 = 0.05;
    let level = 20.0 * AMPLITUDE.log10();
    let mut iq = noise(400, 1e-4);
    add_call(&mut iq, 0, NEAR, AMPLITUDE);
    for ratio in [NARROW, WIDE] {
        let output = |threshold| receive(&iq, ratio, NEAR, ClusterSquelch::Manual(threshold));
        let below = output(level - 0.5);
        assert!(!below.silent, "{ratio}");
        assert!(below.audio.len() >= MEASURED_FRAMES, "{ratio}");
        let above = output(level + 0.5);
        assert!(above.silent && above.audio.is_empty(), "{ratio}");
    }
}

/// The lowest level in decibels, in steps of 1, at which at least half of
/// the looks find a call. Bisected, as a stronger call is never harder.
fn sensitivity(ratio: u32, offset: i32) -> i16 {
    const LOOKS: usize = 30;
    let background = noise(10 * LOOKS, 0.1);
    let found = |level: i16| {
        let mut iq = background.clone();
        let amplitude = 0.003 * 10_f32.powf(f32::from(level) / 20.0);
        add_call(&mut iq, 0, offset, amplitude);
        nominations(&iq, ratio, &[offset])[0] >= LOOKS / 2
    };
    let (mut missed, mut heard) = (-1, 15);
    assert!(!found(missed) && found(heard), "the range is off");
    while heard - missed > 1 {
        let level = i16::midpoint(missed, heard);
        if found(level) {
            heard = level;
        } else {
            missed = level;
        }
    }
    heard
}

#[test]
fn a_weak_call_is_found_at_the_same_level_in_a_narrow_and_a_wide_window() {
    let narrow = sensitivity(NARROW, NEAR);
    for offset in [NEAR, EDGE, -EDGE] {
        let wide = sensitivity(WIDE, offset);
        assert!(
            wide.abs_diff(narrow) <= 1,
            "{offset}: {wide} against {narrow}"
        );
    }
}

/// The strong signal is about 70 dB over the noise of a channel. Its
/// neighbors, its fractions, its mirror and both edges stay quiet, and a weak
/// call is still found. The I and Q of this capture are perfectly balanced,
/// so the mirror shows only that the transform makes none. A real receiver
/// has an image there, which this test says nothing about.
#[test]
fn a_strong_signal_opens_no_other_channel_of_a_wide_window_and_hides_none() {
    const WEAK: i32 = 600_000;
    for strong in [-400_000, 400_000, EDGE] {
        let quiet = [
            -strong,
            strong - 25_000,
            strong - 50_000,
            strong / 2,
            strong / 3,
            -875_000,
            NEAR,
        ];
        let mut iq = noise(600, 0.005);
        add_call(&mut iq, 100, strong, 0.7);
        add_call(&mut iq, 200, WEAK, 0.002);
        let mut offsets = vec![strong, WEAK];
        offsets.extend(quiet);
        let looks = nominations(&iq, WIDE, &offsets);
        assert!(looks[0] > 45 && looks[1] > 35, "{strong}: {looks:?}");
        assert!(looks[2..].iter().all(|&n| n == 0), "{strong}: {looks:?}");
    }
}

#[test]
fn noise_alone_opens_no_channel_of_a_wide_window() {
    let offsets: Vec<_> = (-40..40)
        .map(|n| n * 25_000 + 12_500)
        .filter(|&hz: &i32| hz.abs() <= EDGE)
        .collect();
    let looks = nominations(&noise(1_000, 0.05), WIDE, &offsets);
    assert!(looks.iter().all(|&n| n == 0), "{looks:?}");
}
