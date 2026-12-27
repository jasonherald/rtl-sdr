//! Range Search detector fixtures from #1135. No display or live source.
mod common;

use common::{CENTER, channel};
use sdr_scanner::ScannerChannel;
use sdr_scanner::cluster::{ClusterDetector, ClusterLimits, DetectorError, plan_clusters};
use sdr_types::Complex;
use std::f64::consts::TAU;

const RATE: u32 = 2_500_000;
const STRIDE: usize = 25_000;
const DENSE: i32 = 12_500;
const SPARSE: i32 = 25_000;

fn offset(index: i32, spacing: i32) -> i32 {
    (2 * index - 63) * spacing / 2
}

fn channels(spacing: i32) -> Vec<ScannerChannel> {
    (0..64)
        .map(|i| channel("test", offset(i, spacing)))
        .collect()
}

fn detector(channels: &[ScannerChannel]) -> ClusterDetector {
    let limits = ClusterLimits {
        capture_rate_hz: RATE,
        edge_guard_hz: RATE / 10,
        vfo_span_hz: RATE,
        min_center_hz: CENTER,
        max_center_hz: CENTER,
    };
    let plan = plan_clusters(channels, limits).expect("supported geometry");
    assert_eq!(plan.len(), 1);
    ClusterDetector::new(channels, &plan[0], CENTER, f64::from(RATE))
        .expect("every center has a reference")
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "convert unit IQ to the receiver format"
)]
fn mix(samples: &mut [Complex], hz: i32, amplitude: f32) {
    for (v, i) in samples.iter_mut().zip(0_u32..) {
        let t = TAU * f64::from(i) / f64::from(RATE);
        let angle = f64::from(hz) * t - 1.5 * (1000.0 * t).cos() - 3.0 * (100.0 * t).cos();
        let (q, re) = angle.sin_cos();
        *v += Complex::new(re as f32, q as f32) * amplitude;
    }
}

fn frames(rx: &mut ClusterDetector, samples: &[Complex], chunk: usize) -> Vec<Vec<usize>> {
    let mut calls = Vec::new();
    for block in samples.chunks(chunk) {
        rx.push(block, |_, activity| {
            calls.push(
                activity
                    .iter()
                    .filter(|a| a.candidate)
                    .map(|a| a.channel_index)
                    .collect(),
            );
        })
        .expect("valid IQ");
    }
    calls
}

fn assert_calls(rx: &mut ClusterDetector, signals: &[(i32, f32)], expected: &[usize]) {
    rx.reset();
    let mut iq = vec![Complex::default(); 4 * STRIDE];
    for &(offset, level) in signals {
        mix(&mut iq, offset, level);
    }
    let heard = frames(rx, &iq, 997);
    assert_eq!(heard.len(), 4);
    assert_eq!(heard[0], [] as [usize; 0]);
    for row in &heard[1..] {
        assert_eq!(row, expected, "{signals:?}");
    }
}

#[test]
fn both_spacings_reach_every_center_without_extra_nominations() {
    for spacing in [DENSE, SPARSE] {
        let mut rx = detector(&channels(spacing));
        for i in 0..64 {
            assert_calls(
                &mut rx,
                &[(offset(i, spacing), 0.4)],
                &[usize::try_from(i).expect("nonnegative")],
            );
        }
    }
}

#[test]
fn assigned_centers_win_without_promoting_a_shared_edge_or_outside_call() {
    let mut rx = detector(&channels(DENSE));
    for i in [-1, 64] {
        assert_calls(&mut rx, &[(offset(i, DENSE), 0.95)], &[]);
    }
    for i in [-1, 0, 18, 31, 54, 63] {
        assert_calls(&mut rx, &[(offset(i, DENSE) + DENSE / 2, 0.95)], &[]);
    }
    assert_calls(
        &mut rx,
        &[(offset(30, DENSE), 0.6), (offset(31, DENSE), 0.3)],
        &[30, 31],
    );
    assert_calls(
        &mut rx,
        &[(offset(2, DENSE), 0.9), (offset(48, DENSE), 0.0001)],
        &[2, 48],
    );
}

fn noise(mut seed: u32) -> impl FnMut() -> f32 {
    move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let [a, b, ..] = seed.to_be_bytes();
        f32::from(i16::from_be_bytes([a, b])) / 32768.0
    }
}

#[test]
fn quiet_dc_and_changing_noise_do_not_open_the_dense_grid() {
    let mut rx = detector(&channels(DENSE));
    let mut random = noise(761);
    let mut iq = vec![Complex::default(); STRIDE * 12];
    for level in [0.0, 0.001, 0.1, 0.05, 0.001] {
        for v in &mut iq {
            *v = Complex::new(0.5 + level * random(), -0.2 + level * random());
        }
        assert!(frames(&mut rx, &iq, 4093).iter().all(Vec::is_empty));
    }
}

#[test]
fn reversed_membership_chunking_and_stream_gaps_keep_the_same_rf_identity() {
    let mut list = channels(DENSE);
    list.reverse();
    let mut rx = detector(&list);
    let mut iq = vec![Complex::default(); 4 * STRIDE];
    mix(&mut iq, offset(5, DENSE), 0.5);
    let whole = frames(&mut rx, &iq, iq.len());
    assert_eq!(whole[1], [58]);
    assert_eq!(frames(&mut rx, &iq[..137], 137), [] as [Vec<usize>; 0]);
    rx.reset();
    assert_eq!(whole, frames(&mut rx, &iq, 193));

    // A corrupt transform clears the gate without changing the sample clock.
    iq[137].re = f32::NAN;
    let after = frames(&mut rx, &iq, 137);
    assert_eq!(after[0], [] as [usize; 0]);
    assert_eq!(after[1..], whole[..3]);
}

#[test]
fn missing_flank_cannot_use_the_planned_channels_as_noise() {
    let channels = channels(DENSE);
    let edge = CENTER + 850_000;
    let limits = ClusterLimits {
        capture_rate_hz: RATE,
        edge_guard_hz: 0,
        vfo_span_hz: RATE,
        min_center_hz: edge,
        max_center_hz: edge,
    };
    let windows = plan_clusters(&channels, limits).expect("passbands fit");
    assert!(matches!(
        ClusterDetector::new(&channels, &windows[0], edge, f64::from(RATE)),
        Err(DetectorError::InsufficientReference { .. })
    ));
}

#[test]
fn louder_noise_between_the_reference_regions_does_not_become_a_hit() {
    // A moving average concentrates the noise near the center of this
    // capture, where the clear strips at the grid edges underestimate it.
    let mut rx = detector(&channels(DENSE));
    let mut random = noise(179);
    let mut ring = [Complex::default(); 16];
    let mut sum = Complex::default();
    let mut iq = vec![Complex::default(); STRIDE * 120];
    for (i, v) in iq.iter_mut().enumerate() {
        let j = i % ring.len();
        sum -= ring[j];
        ring[j] = Complex::new(random(), random()) * 0.01;
        sum += ring[j];
        *v = sum;
    }
    let nominations = frames(&mut rx, &iq, STRIDE);
    assert!(nominations.iter().all(Vec::is_empty), "{nominations:?}");
}

#[test]
fn a_modulated_call_survives_a_louder_local_background_and_frequency_error() {
    let mut rx = detector(&channels(DENSE));
    let mut random = noise(257);
    let mut iq = vec![Complex::default(); STRIDE * 12];
    for v in &mut iq {
        *v = Complex::new(random(), random()) * 0.25;
    }
    mix(&mut iq, offset(28, DENSE) + 500, 0.09);
    let heard = frames(&mut rx, &iq, 1193);
    assert_eq!(heard.len(), 12);
    for row in &heard[1..] {
        assert_eq!(row, &[28]);
    }
}

#[test]
fn off_center_calls_on_either_side_stay_with_the_closest_channel() {
    let mut rx = detector(&channels(DENSE));
    for (i, center) in [
        (0, offset(0, DENSE)),
        (29, offset(29, DENSE)),
        (63, offset(63, DENSE)),
    ] {
        for error in [-5_000, -4_000, -3_000, -2_000, 2_000, 3_000, 4_000, 5_000] {
            assert_calls(&mut rx, &[(center + error, 0.85)], &[i]);
        }
    }
}
