//! What a second of a cluster scan costs at each decimation, by stage, in
//! percent of one core. The display FFT is off: it is the same for all.
//!
//! ```text
//! cargo test --release -p sdr-scanner --test cluster_cost -- --ignored --nocapture
//! ```
//!
//! On a Ryzen 9 PRO 8945HS, while no channel calls and during a call:
//!
//! | MS/s | 1 | 2 | 4 | 8 | as for NFM |
//! | ---: | ---: | ---: | ---: | ---: | ---: |
//! | 2.5 | 1.3 / 5.4 | 6.4 / 9.5 | 4.4 / 7.1 | 2.9 / 5.5 | 1.6 / 3.6 |
//! | 10 | 5.4 / 14.0 | 26.2 / 31.7 | 17.7 / 21.7 | 11.7 / 14.9 | 4.1 / 6.1 |
//!
//! No decimation is cheaper than a low one. The first filter of a decimation
//! runs at the full rate, and for a ratio of 2 it has 69 taps.

use sdr_pipeline::iq_frontend::{FftWindow, IqFrontend};
use sdr_scanner::ScannerChannel;
use sdr_scanner::cluster::{
    ClusterConfig, ClusterDetector, ClusterLimits, ClusterReceiver, ClusterRotation,
    ClusterSquelch, ScanCluster,
};
use sdr_types::Complex;
use std::time::Instant;

mod common;
#[path = "common/noise.rs"]
mod noise;
#[path = "common/signal.rs"]
mod signal;
use common::{CENTER, channel};

/// Small enough for the narrowest window that is measured.
const OFFSET_HZ: i32 = 15_000;
const READ_PAIRS: usize = 16_384;
const FFT_SIZE: usize = 2_048;
const ROUNDS: usize = 5;
/// How many of the captures make a second.
const CAPTURES: u32 = 2;
const SECONDS: f64 = 0.5;

/// A carrier and some noise, so that no stage sees denormals or zeros.
fn iq(rate: u32, amplitude: f32) -> Vec<Complex> {
    let mut noise = noise::Noise::new(0.01);
    let step = std::f64::consts::TAU * f64::from(OFFSET_HZ) / f64::from(rate);
    (0..rate / CAPTURES)
        .map(|n| signal::carrier(step * f64::from(n)) * amplitude + noise.sample())
        .collect()
}

/// The best of several runs, in percent of one core for real time.
fn load(mut run: impl FnMut()) -> f64 {
    let best = (0..ROUNDS)
        .map(|_| {
            let start = Instant::now();
            run();
            start.elapsed().as_secs_f64()
        })
        .fold(f64::INFINITY, f64::min);
    best / SECONDS * 100.0
}

fn decimated(input: &[Complex], rate: f64, ratio: u32, correct: bool) -> (f64, Vec<Complex>) {
    let mut frontend =
        IqFrontend::new(rate, ratio, FFT_SIZE, FftWindow::Nuttall, true).expect("frontend");
    frontend.set_fft_enabled(false);
    frontend.set_iq_correction(correct);
    let mut block = vec![Complex::default(); READ_PAIRS];
    let mut output = Vec::with_capacity(input.len());
    let mut spectrum = vec![0.0; FFT_SIZE];
    let mut cost = f64::INFINITY;
    for _ in 0..ROUNDS {
        output.clear();
        let start = Instant::now();
        for read in input.chunks(READ_PAIRS) {
            let (n, _) = frontend
                .process(read, &mut block, &mut spectrum)
                .expect("IQ");
            output.extend_from_slice(&block[..n]);
        }
        cost = cost.min(start.elapsed().as_secs_f64());
    }
    (cost / SECONDS * 100.0, output)
}

struct Case {
    channels: [ScannerChannel; 2],
    window: ScanCluster,
    config: ClusterConfig,
    rate: f64,
}

impl Case {
    fn receiver(&self) -> ClusterReceiver {
        let Self { config, rate, .. } = *self;
        ClusterReceiver::new(&self.channels, &self.window, CENTER, rate, config).expect("receiver")
    }

    fn detect(&self, input: &[Complex]) -> f64 {
        load(|| {
            let mut detector =
                ClusterDetector::new(&self.channels, &self.window, CENTER, self.rate)
                    .expect("detector");
            detector.push(input, |_, _| {}).expect("IQ");
        })
    }

    fn receive(&self, input: &[Complex], read: usize) -> f64 {
        load(|| {
            let mut receiver = self.receiver();
            for read in input.chunks(read) {
                receiver.push(read, |_| {}).expect("IQ");
            }
        })
    }

    fn prepare_ms(&self) -> f64 {
        load(|| drop(self.receiver())) / 100.0 * SECONDS * 1_000.0
    }
}

fn case(rate: f64) -> Case {
    Case {
        channels: [channel("call", OFFSET_HZ), channel("quiet", -OFFSET_HZ)],
        window: ScanCluster {
            center_hz: CENTER,
            center_range_hz: CENTER..=CENTER,
            channel_indices: vec![0, 1],
        },
        config: ClusterConfig {
            squelch: ClusterSquelch::Manual(-40.0),
            ..ClusterConfig::default()
        },
        rate,
    }
}

#[test]
#[ignore = "release-mode cost of each stage by receiver rate and decimation"]
fn the_cost_of_a_second_by_decimation() {
    eprintln!("MS/s ratio | frontend detector path | quiet call | prepare ms | IQ correction");
    for (rate, ratios) in [
        (2_400_000, &[1, 2, 4, 8, 32][..]),
        (2_500_000, &[1, 2, 4, 8, 32]),
        (10_000_000, &[1, 2, 4, 8, 16, 128]),
    ] {
        let (calling, quiet) = (iq(rate, 0.4), iq(rate, 0.0));
        let rate = f64::from(rate);
        for &ratio in ratios {
            let case = case(rate / f64::from(ratio));
            let (frontend, calling) = decimated(&calling, rate, ratio, false);
            let (corrected, quiet) = decimated(&quiet, rate, ratio, true);
            let detector = case.detect(&quiet);
            let read = READ_PAIRS / ratio as usize;
            let (idle, busy) = (case.receive(&quiet, read), case.receive(&calling, read));
            eprintln!(
                "{:4.1} {ratio:5} | {frontend:7.2}% {detector:7.2}% {:5.2}% | {:5.2}% {:5.2}% | {:.2} | {:+.2}%",
                rate / 1e6,
                busy - idle,
                frontend + idle,
                frontend + busy,
                case.prepare_ms(),
                corrected - frontend,
            );
        }
    }
}

/// Every channel overlaps the next, so that each window has to be cut. The
/// plan runs once for each start and each edit of the list.
#[test]
#[ignore = "release-mode time to plan a long list"]
fn the_time_to_plan_a_long_list() {
    eprintln!("MS/s channels windows | ms");
    for (rate, count) in [
        (2_500_000, 80),
        (2_500_000, 500),
        (2_500_000, 1_000),
        (10_000_000, 80),
        (10_000_000, 500),
        (10_000_000, 1_000),
    ] {
        let channels: Vec<_> = (0..count)
            .map(|n| ScannerChannel {
                bandwidth: 20_000.0,
                ..channel("run", n * 12_500)
            })
            .collect();
        let limits = ClusterLimits {
            capture_rate_hz: rate,
            edge_guard_hz: rate / 10,
            vfo_span_hz: rate,
            min_center_hz: 0,
            max_center_hz: u64::from(u32::MAX),
        };
        let plan = || {
            let (channels, config) = (channels.clone(), ClusterConfig::default());
            ClusterRotation::new(channels, limits, CENTER, f64::from(rate), config).expect("a plan")
        };
        let ms = load(|| drop(plan())) / 100.0 * SECONDS * 1_000.0;
        let windows = plan().visit().1;
        eprintln!(
            "{:4.1} {count:8} {windows:7} | {ms:.1}",
            f64::from(rate) / 1e6
        );
    }
}
