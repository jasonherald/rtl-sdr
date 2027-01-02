//! What the detector takes for the quiet level, against what a squelch
//! measures behind the filter of a receive path.
use super::*;
use crate::cluster::receiver::path::Path;
use crate::cluster::tests::nfm;
use crate::cluster::{AutoStart, ClusterConfig, ClusterDetector, ClusterSquelch, ScanCluster};
use sdr_dsp::channel::RxVfo;
use sdr_dsp::noise::ChannelLevel;
use sdr_types::{Complex, Stereo};

#[path = "../../../../tests/common/noise.rs"]
mod noise;

mod recording;
#[path = "../../../../tests/common/signal.rs"]
mod signal;

const CENTER: u64 = 146_000_000;
/// Of an NFM path, as its demodulator asks for it.
const IF_RATE: f64 = 50_000.0;

fn detector(channels: &[ScannerChannel], rate: u32) -> ClusterDetector {
    let window = ScanCluster {
        center_hz: CENTER,
        center_range_hz: CENTER..=CENTER,
        channel_indices: (0..channels.len()).collect(),
    };
    ClusterDetector::new(channels, &window, CENTER, f64::from(rate)).expect("references")
}

/// Each look of the detector on `iq`, with the levels of its channels.
fn looks(detector: &mut ClusterDetector, iq: &[Complex]) -> Vec<Vec<Option<f32>>> {
    let stride = detector.stride;
    let look = |iq: &[Complex]| {
        detector.push(iq, |_, _| {}).expect("IQ");
        let slots = 0..detector.activity.len();
        slots.map(|slot| detector.quiet_level_db(slot)).collect()
    };
    iq.chunks(stride).map(look).collect()
}

fn db(amplitude: f64) -> f64 {
    20.0 * amplitude.log10()
}

fn mean(values: impl ExactSizeIterator<Item = f64>) -> f64 {
    let count = u32::try_from(values.len()).expect("a short capture");
    values.sum::<f64>() / f64::from(count)
}

/// The mean amplitude behind the filter of the path, in dB, as the squelch
/// takes it. Without the time in which the filters fill.
fn measured_db(channel: &ScannerChannel, rate: u32, iq: &[Complex]) -> f64 {
    let offset = channel.frequency_hz().cast_signed() - CENTER.cast_signed();
    let offset = f64::from(i32::try_from(offset).expect("in the window"));
    let mut vfo =
        RxVfo::new(f64::from(rate), IF_RATE, channel.bandwidth, offset).expect("a filter");
    let mut output = vec![Complex::default(); iq.len()];
    let count = vfo.process(iq, &mut output).expect("IQ");
    let settled = output[count / 5..count].iter();
    db(mean(settled.map(|s| f64::from(s.amplitude()))))
}

fn with_bandwidths(channels: impl IntoIterator<Item = (u64, f64)>) -> Vec<ScannerChannel> {
    let channel = |(hz, bandwidth)| ScannerChannel {
        bandwidth,
        ..nfm(hz)
    };
    channels.into_iter().map(channel).collect()
}

/// At each rate: near the center, in between, and at both edges. The detector
/// hears two thirds of the time, so a narrow channel differs by chance.
#[test]
fn the_detector_knows_the_level_that_a_squelch_measures_behind_the_filter() {
    for rate in [2_400_000, 2_500_000, 10_000_000_u32] {
        let mut noise = noise::Noise::new(0.02);
        let iq: Vec<_> = (0..rate * 2 / 5).map(|_| noise.sample()).collect();
        let edge = u64::from(rate) * 2 / 5;
        let channels = with_bandwidths([
            (CENTER - edge + 10_000, 9_000.0),
            (CENTER - edge / 2, 25_000.0),
            (CENTER - 60_000, 1_000.0),
            (CENTER + 60_000, 12_500.0),
            (CENTER + edge / 2, 6_250.0),
            (CENTER + edge - 25_000, 50_000.0),
        ]);
        let levels = looks(&mut detector(&channels, rate), &iq);
        for (slot, channel) in channels.iter().enumerate() {
            let quiet = levels.iter().map(|look| look[slot].expect("no call"));
            let detected = db(mean(quiet.map(|db| 10_f64.powf(f64::from(db) / 20.0))));
            let error = detected - measured_db(channel, rate, &iq);
            let bandwidth = channel.bandwidth;
            eprintln!("{rate} {bandwidth} {error:+.2}");
            let close = if bandwidth < 2_000.0 { 0.6 } else { 0.25 };
            assert!(error.abs() < close, "{rate} {bandwidth}: {error:+.2} dB");
        }
    }
}

/// The detector takes the constant part of the samples away, and the path
/// does not. A level without it would let the gate open on nothing.
#[test]
fn a_channel_over_the_center_has_the_spike_of_the_receiver_in_its_level() {
    const RATE: u32 = 250_000;
    const SPIKE: f32 = 0.0005;
    let mut noise = noise::Noise::new(0.005);
    let spike = Complex::new(SPIKE, SPIKE);
    let iq: Vec<_> = (0..RATE).map(|_| noise.sample() + spike).collect();
    let channels = with_bandwidths([(CENTER + 2_000, 12_500.0), (CENTER + 50_000, 12_500.0)]);
    let levels = looks(&mut detector(&channels, RATE), &iq);
    for (slot, channel) in channels.iter().enumerate() {
        let quiet = levels.iter().map(|look| look[slot].expect("no call"));
        let error = mean(quiet.map(f64::from)) - measured_db(channel, RATE, &iq);
        assert!(error.abs() < 1.0, "{slot}: {error:+.2} dB");
    }
}

/// Entries for two tones on one channel.
#[test]
fn a_channel_that_is_listed_twice_is_measured_once_for_each_look() {
    const RATE: u32 = 250_000;
    let channels = [nfm(CENTER + 50_000), nfm(CENTER + 50_000)];
    let mut detector = detector(&channels, RATE);
    let mut levels = Levels::new(QuietLevels::default(), &channels, &detector);
    let mut noise = noise::Noise::new(0.02);
    let mut looks = 0;
    while !levels
        .table
        .get(&LevelKey::of(&channels[0]))
        .is_some_and(ChannelLevel::is_known)
    {
        let iq: Vec<_> = (0..detector.stride).map(|_| noise.sample()).collect();
        detector.push(&iq, |_, _| {}).expect("IQ");
        levels.observe(&detector);
        looks += 1;
        assert!(looks <= 12);
    }
    assert_eq!(looks, 12, "three pieces of 40 ms");
}

/// The spectrum has no call on either channel then, and no quiet one.
#[test]
fn a_signal_between_two_channels_is_the_level_of_neither() {
    const RATE: u32 = 250_000;
    let channels = [nfm(CENTER + 50_000), nfm(CENTER + 62_500)];
    let mut noise = noise::Noise::new(0.005);
    let mut add = |amplitude: f32| -> Vec<_> {
        let step = std::f64::consts::TAU * 56_250.0 / f64::from(RATE);
        (0..RATE / 2)
            .map(|n| noise.sample() + signal::carrier(step * f64::from(n)) * amplitude)
            .collect()
    };
    let mut detector = detector(&channels, RATE);
    let none = |looks: &[Vec<Option<f32>>]| looks.iter().flatten().all(Option::is_none);
    assert!(none(&looks(&mut detector, &add(0.1))));
    assert!(!none(&looks(&mut detector, &add(0.0))));
}

/// A path that hears noise, and the level that is known after it.
fn visited(path: &mut Path, levels: &mut QuietLevels, peak: f32, ms: usize) -> Option<f32> {
    let mut noise = noise::Noise::new(peak);
    let iq: Vec<_> = (0..ms * 250).map(|_| noise.sample()).collect();
    let mut audio = vec![Stereo::default(); 4_800];
    path.begin_visit(levels);
    for block in iq.chunks(2_500) {
        path.process(block, &mut audio).expect("IQ");
    }
    path.end_visit(levels);
    let level = levels.get(&LevelKey::of(&narrow()));
    level.map(ChannelLevel::level_db)
}

fn narrow() -> ScannerChannel {
    ScannerChannel {
        bandwidth: 1_000.0,
        ..nfm(CENTER + 50_000)
    }
}

fn path() -> Path {
    let config = ClusterConfig {
        squelch: ClusterSquelch::Auto(AutoStart::Remember),
        ..ClusterConfig::default()
    };
    let channels = [narrow()];
    let detector = detector(&channels, 250_000);
    Path::new(0, &channels[0], CENTER, &detector, config).expect("a path")
}

#[test]
fn a_path_does_not_keep_a_level_that_only_settled() {
    let mut levels = QuietLevels::default();
    assert_eq!(visited(&mut path(), &mut levels, 0.02, 2_000), None);
    levels.observe(LevelKey::of(&narrow()), -20.0, Duration::from_millis(120));
    let level = visited(&mut path(), &mut levels, 0.02, 2_000);
    assert!(level.is_some_and(|db| db < -40.0), "{level:?}");
}

#[test]
fn the_empty_filters_of_short_checks_are_not_a_fall() {
    let mut levels = QuietLevels::default();
    let quiet = measured_level(0.02);
    levels.observe(LevelKey::of(&narrow()), quiet, Duration::from_secs(2));
    for _ in 0..6 {
        let level = visited(&mut path(), &mut levels, 0.02, 90);
        assert_eq!(level, Some(quiet));
    }
}

/// Of the narrow channel, in noise of `peak`.
fn measured_level(peak: f32) -> f32 {
    let mut noise = noise::Noise::new(peak);
    let iq: Vec<_> = (0..250_000).map(|_| noise.sample()).collect();
    let level = measured_db(&narrow(), 250_000, &iq);
    format!("{level}").parse().expect("a level")
}
