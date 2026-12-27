//! Cluster sensing follows the processed IQ stream even when the display
//! FFT skips samples, sees the opposite sideband, or is suspended.

use sdr_pipeline::iq_frontend::{FftWindow, IqFrontend};
use sdr_scanner::cluster::{ClusterDetector, ClusterLimits, plan_clusters};
use sdr_scanner::{ChannelKey, DEFAULT_DWELL_MS, DEFAULT_HANG_MS, ScannerChannel};
use sdr_types::{Complex, DemodMode};

const CENTER: u64 = 146_000_000;
const LIMITS: ClusterLimits = ClusterLimits {
    capture_rate_hz: 500_000,
    edge_guard_hz: 50_000,
    vfo_span_hz: 250_000,
    min_center_hz: CENTER,
    max_center_hz: CENTER,
};

type Frame = (u64, [bool; 2]);

fn detector(frontend: &IqFrontend) -> ClusterDetector {
    // Put the higher bookmark first to also check ordering after planning.
    let channels = [CENTER + 40_000, CENTER - 40_000].map(|frequency_hz| ScannerChannel {
        key: ChannelKey {
            name: frequency_hz.to_string(),
            frequency_hz,
        },
        demod_mode: DemodMode::Nfm,
        bandwidth: 12_500.0,
        ctcss: None,
        voice_squelch: None,
        priority: 0,
        dwell_ms: DEFAULT_DWELL_MS,
        hang_ms: DEFAULT_HANG_MS,
    });
    let plan = plan_clusters(&channels, LIMITS).expect("both channels fit");
    ClusterDetector::new(
        &channels,
        &plan[0],
        CENTER,
        frontend.effective_sample_rate(),
    )
    .expect("valid decimated capture")
}

#[allow(clippy::cast_possible_truncation, reason = "unit amplitude IQ samples")]
fn burst() -> Vec<Complex> {
    // 40 ms quiet, a 100 ms off-bin carrier, then 80 ms for release.
    let mut iq = vec![Complex::default(); 110_000];
    let step = std::f64::consts::TAU * 40_313.0 / f64::from(LIMITS.capture_rate_hz);
    for (sample, i) in iq[20_000..70_000].iter_mut().zip(0_u32..) {
        let (sin, cos) = (step * f64::from(i)).sin_cos();
        *sample = Complex::new(cos as f32, sin as f32);
    }
    iq
}

fn replay(
    input: &[Complex],
    invert: bool,
    fft_size: usize,
    fps: f64,
    chunk: usize,
    visible: impl Fn(usize) -> bool,
) -> (Vec<Frame>, usize) {
    let mut frontend = IqFrontend::new(
        f64::from(LIMITS.capture_rate_hz),
        2,
        fft_size,
        FftWindow::Nuttall,
        true,
    )
    .expect("valid frontend");
    frontend.set_invert_iq(invert);
    frontend.set_fft_rate(fps);
    let mut detector = detector(&frontend);
    let mut processed = vec![Complex::default(); chunk];
    let mut fft = vec![0.0; fft_size];
    let mut trace = Vec::new();
    let mut frames = 0;
    for (i, block) in input.chunks(chunk).enumerate() {
        let enabled = visible(i * chunk);
        frontend.set_fft_enabled(enabled);
        let (count, ready) = frontend
            .process(block, &mut processed, &mut fft)
            .expect("IQ");
        assert!(enabled || !ready);
        frames += usize::from(ready);
        detector
            .push(&processed[..count], |end, activity| {
                assert_eq!(activity.len(), 2);
                assert_eq!(
                    [activity[0].channel_index, activity[1].channel_index],
                    [0, 1]
                );
                trace.push((end, [activity[0].candidate, activity[1].candidate]));
            })
            .expect("valid IQ");
    }
    (trace, frames)
}

fn assert_burst(trace: &[Frame], expected: [bool; 2]) {
    // The carrier occupies processed samples 10,000..35,000. Allow time for
    // the FIR delay and detector attack, but require a hit during the call.
    assert!(
        trace
            .iter()
            .any(|&(end, flags)| { (20_000..35_000).contains(&end) && flags == expected })
    );
    for &(end, flags) in trace {
        assert!(
            flags == [false, false] || flags == expected,
            "mirror at {end}"
        );
    }
    assert_eq!(trace.last().expect("release").1, [false, false]);
}

#[test]
fn display_gating_and_chunk_boundaries_preserve_detection_after_iq_inversion() {
    let input = burst();
    let (inverted, frames) = replay(&input, true, 512, 60.0, 1024, |_| true);
    assert!(frames > 1);
    assert_burst(&inverted, [false, true]);

    let (hidden, frames) = replay(&input, true, 4096, 1.0, 4093, |_| false);
    assert_eq!(frames, 0);
    assert_eq!(hidden, inverted);

    // Minimize before the burst and restore after the carrier disappears.
    let (toggled, frames) = replay(&input, true, 2048, 5.0, 757, |n| {
        !(15_000..75_000).contains(&n)
    });
    assert_eq!(frames, 2);
    assert_eq!(toggled, inverted);

    let (normal, _) = replay(&input, false, 512, 60.0, 1024, |_| true);
    assert_burst(&normal, [true, false]);
}
