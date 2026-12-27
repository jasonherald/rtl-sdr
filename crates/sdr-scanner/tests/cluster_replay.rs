//! Synthetic NFM replay at the RF candidate boundary. A nomination still
//! needs squelch and tone verification before it can own the speaker.

use sdr_radio::af_chain::CtcssMode;
use sdr_scanner::cluster::{ClusterDetector, ClusterLimits, plan_clusters};
use sdr_scanner::{ChannelKey, DEFAULT_DWELL_MS, DEFAULT_HANG_MS, ScannerChannel};
use sdr_types::{Complex, DemodMode};
use std::f32::consts::TAU;
use std::ops::Range;

const CENTER: u64 = 146_000_000;
const RATE: u32 = 512_000;
const PER_MS: usize = RATE as usize / 1_000;
const STRONG: Range<usize> = 113..397;
const WEAK: Range<usize> = 185..279;
const SHORT: Range<usize> = 223..265;

fn channel(name: &str, offset: i16) -> ScannerChannel {
    ScannerChannel {
        key: ChannelKey {
            name: name.into(),
            frequency_hz: CENTER.strict_add_signed(i64::from(offset)),
        },
        demod_mode: DemodMode::Nfm,
        bandwidth: 12_500.0,
        ctcss: None,
        voice_squelch: None,
        priority: 0,
        dwell_ms: DEFAULT_DWELL_MS,
        hang_ms: DEFAULT_HANG_MS,
    }
}

fn noise_recording() -> Vec<Complex> {
    let mut seed = 0x51b2_c034_u32;
    let mut noise = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let [hi, lo, ..] = seed.to_be_bytes();
        f32::from(i16::from_be_bytes([hi, lo])) * (0.04 / 32_768.0)
    };
    (0..PER_MS * 500)
        .map(|_| Complex::new(noise(), noise()))
        .collect()
}

fn mix_nfm(iq: &mut [Complex], call_ms: Range<usize>, offset_hz: f32, gain: f32) {
    let step = TAU / 512_000.0;
    let (mut phase, mut audio, mut tone) = (0.0_f32, 0.0_f32, 0.0_f32);
    for sample in &mut iq[call_ms.start * PER_MS..call_ms.end * PER_MS] {
        let hz = offset_hz + 1_700.0 * audio.sin() + 300.0 * tone.sin();
        phase = (phase + hz * step) % TAU;
        audio = (audio + 790.0 * step) % TAU;
        tone = (tone + 100.0 * step) % TAU;
        let (q, i) = phase.sin_cos();
        *sample += Complex::new(i, q) * gain;
    }
}

fn detector(channels: &[ScannerChannel]) -> ClusterDetector {
    let limits = ClusterLimits {
        capture_rate_hz: RATE,
        edge_guard_hz: 16_000,
        vfo_span_hz: RATE,
        min_center_hz: CENTER,
        max_center_hz: CENTER,
    };
    let plan = plan_clusters(channels, limits).expect("fixed capture");
    assert_eq!(plan.len(), 1);
    ClusterDetector::new(channels, &plan[0], CENTER, f64::from(RATE)).expect("NFM detector")
}

fn replay(iq: &[Complex]) -> [Vec<u64>; 5] {
    let mut channels = [
        channel("short call", -18_750),
        channel("strong", 31_250),
        channel("quiet", -31_250),
        channel("weak", 18_750),
        channel("different tone", 18_750),
    ];
    channels[4].ctcss = Some(CtcssMode::Tone(123.0));
    let mut detector = detector(&channels);
    let mut edges: [Vec<u64>; 5] = Default::default();
    let mut updates = 0;
    // Block boundaries deliberately drift relative to the detector clock.
    for block in iq.chunks(1_009) {
        detector
            .push(block, |end_sample, activity| {
                updates += 1;
                assert_eq!(activity.len(), channels.len());
                for (index, item) in activity.iter().enumerate() {
                    assert_eq!(item.channel_index, index);
                    let history = &mut edges[index];
                    let was_active = history.len() % 2 == 1;
                    if item.candidate != was_active {
                        history.push(end_sample);
                    }
                }
            })
            .expect("valid IQ");
    }
    assert_eq!(updates, 50, "500 ms of IQ at a 10 ms cadence");
    edges
}

fn check_call(edges: &[u64], call_ms: Range<usize>) {
    assert_eq!(
        edges.len(),
        2,
        "expected one call at {call_ms:?} ms, got {edges:?}"
    );
    // Two frames to open, three to release. Allow for alignment of the
    // transmitter edges with the detector's roughly 10 ms sampling cadence.
    let onset = (call_ms.start * PER_MS) as u64;
    let end = (call_ms.end * PER_MS) as u64;
    let ms = PER_MS as u64;
    assert!(
        (onset + 8 * ms..=onset + 32 * ms).contains(&edges[0]),
        "{edges:?}"
    );
    assert!(
        (end + 18 * ms..=end + 45 * ms).contains(&edges[1]),
        "{edges:?}"
    );
    eprintln!(
        "Call {call_ms:?} ms, attack {} µs, release {} µs",
        (edges[0] - onset) * 1_000 / ms,
        (edges[1] - end) * 1_000 / ms
    );
}

#[test]
fn noise_alone_never_nominates_a_bookmark() {
    for edges in replay(&noise_recording()) {
        assert_eq!(edges, []);
    }
}

#[test]
fn overlapping_calls_keep_independent_candidate_edges_in_noise() {
    let mut iq = noise_recording();
    mix_nfm(&mut iq, STRONG, 31_250.0, 0.55);
    mix_nfm(&mut iq, WEAK, 18_750.0, 0.045);
    mix_nfm(&mut iq, SHORT, -18_750.0, 0.08);
    let [short, strong, quiet, weak, wrong_tone] = replay(&iq);
    check_call(&strong, STRONG);
    check_call(&weak, WEAK);
    check_call(&short, SHORT);
    assert_eq!(quiet, []);
    // Both bookmarks see the carrier, even though 100 Hz fails the
    // second bookmark's 123 Hz gate at the later verification stage.
    assert_eq!(weak, wrong_tone);
}

#[test]
fn simultaneous_neighbors_do_not_set_the_noise_floor_for_each_other() {
    let mut iq = noise_recording();
    let offsets = [-31_250, -18_750, -6_250, 6_250, 18_750, 31_250];
    // Five contiguous 12.5 kHz calls and one silent bookmark. The
    // middle channel is weaker than either of its immediate neighbors.
    for (offset, gain) in offsets.into_iter().zip([0.18, 0.15, 0.03, 0.15, 0.18]) {
        mix_nfm(&mut iq, 125..275, f32::from(offset), gain);
    }
    let channels = offsets.map(|offset| channel("adjacent", offset));
    let mut detector = detector(&channels);
    let mut frames = 0;
    let ms = PER_MS as u64;
    detector
        .push(&iq, |end, activity| {
            assert!(!activity[5].candidate);
            if (160 * ms..270 * ms).contains(&end) {
                assert!(
                    activity[..5].iter().all(|ch| ch.candidate),
                    "{end} {activity:?}"
                );
                frames += 1;
            }
        })
        .expect("valid IQ");
    assert_eq!(frames, 11);
}
