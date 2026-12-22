//! WEFAX acquisition and release on recorded NMF audio and synthetic controls.
use sdr_dsp::wefax::WefaxPresenceDetector;

const LIVE_RATE: u32 = 48_000;

/// Integrate the instantaneous frequency so the phase stays continuous.
#[allow(clippy::cast_possible_truncation)]
fn synth(rate: u32, samples: u32, hz: impl Fn(u32) -> f64) -> Vec<f32> {
    let mut phase = 0.0_f64;
    (0..samples)
        .map(|i| {
            phase += std::f64::consts::TAU * hz(i) / f64::from(rate);
            phase.sin() as f32
        })
        .collect()
}

#[test]
fn steady_carriers_never_latch_even_between_probes() {
    for rate in [12_000, LIVE_RATE] {
        for hz in [1500.0, 1700.0, 1837.0, 1900.0, 2100.0, 2300.0] {
            let mut det = WefaxPresenceDetector::new(f64::from(rate));
            let signal = synth(rate, 3 * rate, |_| hz);
            assert!(
                !signal.chunks(257).any(|s| det.update(s)),
                "steady {hz} Hz carrier latched at {rate} Hz"
            );
        }
    }
}

#[test]
fn noise_before_a_carrier_does_not_count_as_fm() {
    let mut det = WefaxPresenceDetector::new(f64::from(LIVE_RATE));
    // Start the carrier late in a block containing static. That mixed
    // block can pass both Goertzel tests on the strength of the tone.
    let (_, mut noise) = read_mono_f32("tests/data/wefax_static_12k.wav");
    noise.truncate(13_047);
    for x in &mut noise {
        *x *= 0.1;
    }
    assert!(!det.update(&noise));
    let carrier = synth(LIVE_RATE, 2 * LIVE_RATE, |_| 1900.0);
    assert!(!carrier.chunks(1024).any(|s| det.update(s)));
}

#[test]
fn slow_fm_survives_turnarounds_but_silence_drops_after_22_blocks() {
    let mut det = WefaxPresenceDetector::new(f64::from(LIVE_RATE));
    let sweep = synth(LIVE_RATE, 5 * LIVE_RATE, |i| {
        let t = f64::from(i) / f64::from(LIVE_RATE);
        1900.0 + 400.0 * (std::f64::consts::TAU * 0.2 * t).sin()
    });
    let (full_blocks, _) = sweep.as_chunks::<1024>();
    let mut blocks = full_blocks.iter();
    let dwell_blocks = 3 * LIVE_RATE as usize / 2 / 1024;
    assert!(blocks.by_ref().take(dwell_blocks).any(|s| det.update(s)));
    assert!(blocks.all(|s| det.update(s)), "lost the sweep");
    for _ in 0..21 {
        assert!(det.update(&[0.0; 1024]));
    }
    assert!(!det.update(&[0.0; 1024]));
}

#[test]
fn invalid_samples_do_not_poison_fm_detection() {
    let mut det = WefaxPresenceDetector::new(f64::from(LIVE_RATE));
    assert!(!det.update(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY]));
    let carrier = synth(LIVE_RATE, LIVE_RATE, |_| 1900.0);
    assert!(!det.update(&carrier));
    assert!(det.has_carrier());
    let sweep = synth(LIVE_RATE, LIVE_RATE, |i| {
        1500.0 + 800.0 * f64::from(i) / f64::from(LIVE_RATE)
    });
    assert!(det.update(&sweep));
}

#[test]
fn live_phasing_latches_and_preserves_uniform_regions_until_carrier_loss() {
    // At 120 lines/minute the 25 ms white pulse interrupts 475 ms of black.
    let line = LIVE_RATE / 2;
    let audio = synth(LIVE_RATE, 6 * line, |i| {
        if i % line < line / 20 { 2300.0 } else { 1500.0 }
    });
    let mut det = WefaxPresenceDetector::new(f64::from(LIVE_RATE));
    for (i, half_second) in audio.chunks_exact(line as usize).enumerate() {
        let present = det.update(half_second);
        if i >= 2 {
            assert!(present, "missed phasing after the 1.5 s dwell");
        }
    }
    let carrier = synth(LIVE_RATE, 4 * LIVE_RATE, |_| 1500.0);
    for _ in 0..3 {
        assert!(carrier.chunks(1024).all(|s| det.update(s)));
        assert!(audio.chunks(1024).all(|s| det.update(s)));
    }
    assert!(!det.update(&vec![0.0; LIVE_RATE as usize]));
    assert!(!det.has_carrier());
    assert!(!carrier.chunks(1024).any(|s| det.update(s)));
    assert!(det.has_carrier());
    assert!(det.update(&audio), "phasing must re-acquire");
    det.reset();
    assert!(!det.has_carrier());
    assert!(!carrier.chunks(1024).any(|s| det.update(s)));
}

fn read_mono_f32(path: &str) -> (f64, Vec<f32>) {
    let mut r = hound::WavReader::open(path).expect("open");
    let sr = f64::from(r.spec().sample_rate);
    let s = r.samples::<f32>().map(|x| x.expect("s")).collect();
    (sr, s)
}

/// Replay the 12 kHz fixtures at the production rate without extra WAVs.
fn at_live_rate(rate: f64, audio: &[f32]) -> Vec<f32> {
    assert!((rate * 4.0 - f64::from(LIVE_RATE)).abs() < f64::EPSILON);
    audio
        .windows(2)
        .flat_map(|pair| [0.0, 0.25, 0.5, 0.75].map(|t| pair[0] + t * (pair[1] - pair[0])))
        .collect()
}

#[test]
fn nmf_fax_audio_reads_present() {
    let (sr, s) = read_mono_f32("tests/data/wefax_nmf_present_12k.wav");
    let mut det = WefaxPresenceDetector::new(sr);
    for b in s.chunks(1024) {
        det.update(b);
    }
    assert!(det.is_present(), "real NMF fax audio must read present");
}

#[test]
fn boston_recording_latches_within_one_live_scan_dwell() {
    let (rate, audio) = read_mono_f32("tests/data/wefax_nmf_present_12k.wav");
    let live = at_live_rate(rate, &audio);
    let mut det = WefaxPresenceDetector::new(f64::from(LIVE_RATE));
    let dwell = 3 * LIVE_RATE as usize / 2;
    assert!(det.update(&live[..dwell]));
    assert!(live[dwell..].chunks(1024).all(|s| det.update(s)));
}

#[test]
fn static_reads_absent() {
    // Negative control: `wefax_static_12k.wav` is a SYNTHETIC white-noise
    // clip (`sox -n synth whitenoise`, per `tests/data/README.md`), not a
    // real off-air recording. A real static fixture is deferred (#914).
    let (sr, s) = read_mono_f32("tests/data/wefax_static_12k.wav");
    let mut det = WefaxPresenceDetector::new(sr);
    assert!(!s.chunks(1024).any(|b| det.update(b)));
    let mut live = WefaxPresenceDetector::new(f64::from(LIVE_RATE));
    assert!(!at_live_rate(sr, &s).chunks(1024).any(|b| live.update(b)));
}
