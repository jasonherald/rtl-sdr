use super::*;
use crate::cluster::tests::nfm as channel;
use crate::cluster::{ClusterLimits, plan_clusters};
use sdr_types::DemodMode;

// At 256 kS/s a 1024-point transform has 250 Hz bins, so this offset
// falls halfway between bins. One stride is exactly 10 ms.
const RATE: u32 = 256_000;
const CENTER: u64 = 146_000_000;
const OFFSET: u64 = 30_125;
const STEP: usize = 2_560;

fn window(channels: &[ScannerChannel]) -> ScanCluster {
    let limits = ClusterLimits {
        capture_rate_hz: RATE,
        edge_guard_hz: 0,
        vfo_span_hz: RATE,
        min_center_hz: CENTER,
        max_center_hz: CENTER,
    };
    plan_clusters(channels, limits)
        .expect("valid geometry")
        .remove(0)
}

fn detector() -> ClusterDetector {
    let channels = [channel(CENTER + OFFSET)];
    ClusterDetector::new(&channels, &window(&channels), CENTER, f64::from(RATE)).expect("fits")
}

fn carrier(hz: f64) -> Vec<Complex> {
    tone(hz, RATE, RATE / 100)
}

fn tone(hz: f64, rate: u32, len: u32) -> Vec<Complex> {
    #[allow(clippy::cast_possible_truncation)]
    (0..len)
        .map(|i| {
            let phase = std::f64::consts::TAU * hz * f64::from(i) / f64::from(rate);
            Complex::new(phase.cos() as f32, phase.sin() as f32)
        })
        .collect()
}

fn tick(detector: &mut ClusterDetector, samples: &[Complex]) -> (u64, bool) {
    let mut result = None;
    detector
        .push(samples, |end, activity| {
            assert!(result.replace((end, activity[0].candidate)).is_none());
        })
        .expect("valid block");
    result.expect("one update")
}

#[test]
fn silence_observes_release_and_an_isolated_hit_cannot_open() {
    let mut d = detector();
    let tone = carrier(30_125.0);
    let silence = vec![Complex::default(); STEP];
    let decisions = [&tone, &silence, &tone, &tone, &silence, &silence, &silence]
        .map(|block| tick(&mut d, block).1);
    assert_eq!(decisions, [false, false, false, true, true, true, false]);
}

#[test]
fn reset_discards_partial_frames_and_invalid_samples_cannot_latch_activity() {
    let mut d = detector();
    let mut tone = carrier(30_125.0);
    assert!(!tick(&mut d, &tone).1);
    assert!(tick(&mut d, &tone).1);
    d.push(&tone[..500], |_, _| unreachable!())
        .expect("partial");
    d.reset();
    assert_eq!(tick(&mut d, &tone), (1024, false));
    assert_eq!(tick(&mut d, &tone), (3584, true));
    tone[400].re = f32::NAN;
    assert!(!tick(&mut d, &tone).1);
    tone[400].re = 0.0;
    assert!(!tick(&mut d, &tone).1);
    assert!(tick(&mut d, &tone).1);
}

#[test]
fn centered_channel_rejects_dc_but_can_see_sidebands() {
    let channels = [channel(CENTER)];
    let mut d =
        ClusterDetector::new(&channels, &window(&channels), CENTER, f64::from(RATE)).expect("fits");
    let mut iq = vec![Complex::new(0.4, -0.25); STEP];
    for _ in 0..3 {
        assert!(!tick(&mut d, &iq).1);
    }
    for (sample, sideband) in iq.iter_mut().zip(carrier(1_125.0)) {
        *sample += sideband * 0.01;
    }
    assert!(!tick(&mut d, &iq).1);
    assert!(tick(&mut d, &iq).1);
}

#[test]
fn exact_nyquist_edges_use_one_sided_references_without_mirroring() {
    let channels = [channel(CENTER - 121_750), channel(CENTER + 121_750)];
    let mut d =
        ClusterDetector::new(&channels, &window(&channels), CENTER, f64::from(RATE)).expect("fits");
    for (hz, expected) in [(-121_625.0, [true, false]), (121_625.0, [false, true])] {
        d.reset();
        let mut flags = [false; 2];
        d.push(&tone(hz, RATE, RATE * 3 / 100), |_, frame| {
            flags = [frame[0].candidate, frame[1].candidate];
        })
        .expect("valid IQ");
        assert_eq!(flags, expected);
    }
}

#[test]
fn invalid_or_stale_geometry_rejects_the_whole_window() {
    let mut channels = [channel(CENTER), channel(CENTER + OFFSET)];
    let mut cluster = window(&channels);
    for rate in [f64::NAN, f64::INFINITY, f64::MAX, 0.0, -1.0, 64_000.0] {
        assert!(ClusterDetector::new(&channels, &cluster, CENTER, rate).is_err());
    }
    let rate = f64::from(RATE);
    assert!(matches!(
        ClusterDetector::new(&channels, &cluster, CENTER + 1, rate),
        Err(DetectorError::InvalidCenter)
    ));
    assert!(matches!(
        ClusterDetector::new(&channels[..1], &cluster, CENTER, rate),
        Err(DetectorError::InvalidMembership)
    ));
    channels[1].key.frequency_hz = u64::MAX;
    assert!(matches!(
        ClusterDetector::new(&channels, &cluster, CENTER, rate),
        Err(DetectorError::UnsupportedChannel { index: 1 })
    ));
    channels[1] = channel(CENTER);
    channels[1].bandwidth = f64::NAN;
    assert!(ClusterDetector::new(&channels, &cluster, CENTER, rate).is_err());
    channels[1] = channel(CENTER);
    channels[1].demod_mode = DemodMode::Wfm;
    assert!(ClusterDetector::new(&channels, &cluster, CENTER, rate).is_err());
    cluster.channel_indices = vec![0];
    assert!(matches!(
        ClusterDetector::new(&channels, &cluster, CENTER, 12_500.0),
        Err(DetectorError::InsufficientReference { index: 0 })
    ));
    for bad in [vec![], vec![0, 0], vec![1, 0]] {
        cluster.channel_indices = bad;
        assert!(matches!(
            ClusterDetector::new(&channels, &cluster, CENTER, rate),
            Err(DetectorError::InvalidMembership)
        ));
    }
}

#[test]
fn strong_off_bin_carrier_does_not_nominate_adjacent_narrow_channels() {
    let mut channels = [20_000, 21_000, 22_000].map(|offset| channel(CENTER + offset));
    for ch in &mut channels {
        ch.bandwidth = 1_000.0;
    }
    let mut d =
        ClusterDetector::new(&channels, &window(&channels), CENTER, 512_000.0).expect("fits");
    for hz in [21_062.0, 20_938.0, 21_000.0] {
        d.reset();
        let mut last = [false; 3];
        d.push(&tone(hz, 512_000, 30_720), |_, frame| {
            last = [frame[0].candidate, frame[1].candidate, frame[2].candidate];
        })
        .expect("valid IQ");
        assert_eq!(last, [false, true, false], "{hz}");
    }
}

#[test]
fn two_wide_calls_can_share_a_decimated_window() {
    let mut channels = [channel(CENTER - 12_500), channel(CENTER + 12_500)];
    for ch in &mut channels {
        ch.bandwidth = 25_000.0;
    }
    let mut d =
        ClusterDetector::new(&channels, &window(&channels), CENTER, 64_000.0).expect("fits");
    // Mirror the FM signal at +12.5 kHz into the lower half of the window.
    let mut phase = 0.0;
    #[allow(clippy::cast_possible_truncation)]
    let iq: Vec<_> = (0..6_400)
        .map(|i| {
            let step = std::f64::consts::TAU / 64_000.0;
            let t = f64::from(i) * step;
            phase += (12_500.0 + 1_700.0 * (790.0 * t).sin() + 300.0 * (100.0 * t).sin()) * step;
            Complex::new(0.6 * phase.cos() as f32, 0.0)
        })
        .collect();
    let mut decisions = Vec::new();
    d.push(&iq, |_, frame| {
        decisions.push([frame[0].candidate, frame[1].candidate]);
    })
    .expect("valid IQ");
    assert_eq!(decisions[1..], [[true, true]; 9]);
}

#[test]
fn long_transforms_never_skip_or_repeat_an_update() {
    // The narrow passband requires a transform longer than 10 ms.
    let mut channels = [channel(CENTER)];
    channels[0].bandwidth = 1_000.0;
    let mut d =
        ClusterDetector::new(&channels, &window(&channels), CENTER, 512_000.0).expect("fits");
    let mut ends = Vec::new();
    d.push(&[], |_, _| unreachable!()).expect("empty input");
    let input = vec![Complex::default(); 8192 * 3];
    for chunk in input.chunks(619) {
        d.push(chunk, |end, _| ends.push(end)).expect("valid IQ");
    }
    assert_eq!(ends, [8192, 16384, 24576]);
}

#[test]
fn a_distant_carrier_does_not_hide_a_weak_call() {
    let channels = [
        channel(CENTER - OFFSET),
        channel(CENTER + OFFSET),
        channel(CENTER + 90_000),
    ];
    let mut d =
        ClusterDetector::new(&channels, &window(&channels), CENTER, f64::from(RATE)).expect("fits");
    let mut iq = tone(-30_125.0, RATE, RATE / 20);
    for (sample, weak) in iq.iter_mut().zip(tone(30_125.0, RATE, RATE / 20)) {
        *sample += weak * 0.0001;
    }
    let mut last = [false; 3];
    d.push(&iq, |_, frame| {
        last = [frame[0].candidate, frame[1].candidate, frame[2].candidate];
    })
    .expect("valid IQ");
    assert_eq!(last, [true, true, false]);
}

#[test]
fn planned_passbands_cannot_supply_noise_references() {
    // Each channel alone has room for reference strips but together
    // the four occupy every bin.
    let channels = [0, 1, 2, 3].map(|i| channel(CENTER - 18_750 + i * 12_500));
    assert!(matches!(
        ClusterDetector::new(&channels, &window(&channels), CENTER, 50_000.0),
        Err(DetectorError::InsufficientReference { .. })
    ));
}

#[test]
fn fft_failure_clears_an_active_partial_stream_before_returning() {
    let mut d = detector();
    let iq = carrier(30_125.0);
    assert!(!tick(&mut d, &iq).1);
    assert!(tick(&mut d, &iq).1);
    d.push(&iq[..500], |_, _| unreachable!()).expect("partial");
    // A backend expecting a different length fails on the next frame.
    let original = std::mem::replace(&mut d.fft, RustFftEngine::new(64).expect("FFT"));
    assert!(matches!(
        d.push(&iq[500..], |_, _| unreachable!()),
        Err(DspError::BufferTooSmall { .. })
    ));
    assert!(!d.activity[0].candidate);
    d.fft = original;
    assert_eq!(tick(&mut d, &iq), (1024, false));
    assert_eq!(tick(&mut d, &iq), (3584, true));
}
