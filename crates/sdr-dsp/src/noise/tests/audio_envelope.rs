//! The gain envelope that mutes the audio without a click (#331).
use super::*;

//
// Canonical AF rate for envelope timing assertions. All block-
// size and convergence-sample constants below are derived from
// this rate paired with `SQUELCH_ATTACK_SECONDS` /
// `SQUELCH_RELEASE_SECONDS` — keeping them centralized makes it
// obvious which value to update if the time constants change.
const ENV_TEST_SAMPLE_RATE_HZ: f32 = 48_000.0;
/// Short block length used for "fresh envelope stays muted" and
/// "tail preserved across close" assertions — ~2 ms at 48 kHz.
const ENV_SHORT_BLOCK_SAMPLES: usize = 100;
/// Long block length used to let the attack envelope converge
/// fully before the convergence-sample assertion — 20 ms at
/// 48 kHz covers ~10 attack time constants.
const ENV_LONG_BLOCK_SAMPLES: usize = 1_000;
/// Index at which the attack envelope is expected to have
/// converged to within ~1% of the target. 500 samples at
/// 48 kHz = 10 ms, which is 5 attack time constants
/// (`SQUELCH_ATTACK_SECONDS = 0.002 s`) → `exp(-5) ≈ 0.0067`
/// residual, well under the 0.99 gain assertion.
const ENV_CONVERGENCE_SAMPLE_IDX: usize = 500;
/// Numerical tolerance for "silenced" assertions. Envelope
/// gain starts at literal 0.0 so output is exactly 0.0 by
/// construction; the epsilon is pro-forma against future
/// float-math drift.
const ENV_SILENCE_EPSILON: f32 = 1e-6;
/// Stereo sample amplitude used in envelope tests — arbitrary
/// unit value so gain multiplication reads directly as the
/// envelope state.
const ENV_STEREO_SAMPLE_AMP: f32 = 1.0;

/// Fresh envelope starts muted: gate target 0.0, gain 0.0.
/// A stereo buffer processed without any `set_gate_open` call
/// should stay silent.
#[test]
fn squelch_audio_envelope_starts_muted() {
    use sdr_types::Stereo;
    let mut env = SquelchAudioEnvelope::new(ENV_TEST_SAMPLE_RATE_HZ).unwrap();
    // Use a non-zero input so the "output is 0" assertion is
    // actually exercising the envelope (an all-zero input
    // would pass even if the envelope were broken).
    let mut buf = vec![Stereo { l: 0.5, r: 0.5 }; ENV_SHORT_BLOCK_SAMPLES];
    env.process_stereo(&mut buf);
    for (i, s) in buf.iter().enumerate() {
        assert!(
            s.l.abs() < ENV_SILENCE_EPSILON,
            "sample {i} L not silenced: {}",
            s.l
        );
        assert!(
            s.r.abs() < ENV_SILENCE_EPSILON,
            "sample {i} R not silenced: {}",
            s.r
        );
    }
}

/// Attack ramp: on gate open, the per-sample gain rises
/// smoothly toward 1.0. After several ms the envelope has
/// converged and the output matches the input.
#[test]
fn squelch_audio_envelope_ramps_up_on_gate_open() {
    use sdr_types::Stereo;
    let mut env = SquelchAudioEnvelope::new(ENV_TEST_SAMPLE_RATE_HZ).unwrap();
    env.set_gate_open(true);
    let mut buf = vec![
        Stereo {
            l: ENV_STEREO_SAMPLE_AMP,
            r: ENV_STEREO_SAMPLE_AMP
        };
        ENV_LONG_BLOCK_SAMPLES
    ];
    env.process_stereo(&mut buf);
    // First sample: partially ramped up. Not the full input
    // (that would be a hard gate), not zero (that would be
    // stuck muted).
    assert!(buf[0].l > 0.0 && buf[0].l < 0.5);
    // By `ENV_CONVERGENCE_SAMPLE_IDX` (5 attack time constants
    // at 48 kHz) the envelope is within ~1% of the target.
    assert!(
        buf[ENV_CONVERGENCE_SAMPLE_IDX].l > 0.99,
        "envelope should converge by sample {ENV_CONVERGENCE_SAMPLE_IDX}, got {}",
        buf[ENV_CONVERGENCE_SAMPLE_IDX].l
    );
}

/// Release ramp on gate close: envelope decays smoothly
/// toward 0 across ~5 ms. Tail of the previous block's audio
/// is NOT clipped on the first sample after close.
#[test]
fn squelch_audio_envelope_preserves_tail_on_close() {
    use sdr_types::Stereo;
    let mut env = SquelchAudioEnvelope::new(ENV_TEST_SAMPLE_RATE_HZ).unwrap();
    // Open and converge.
    env.set_gate_open(true);
    let mut ramp = vec![
        Stereo {
            l: ENV_STEREO_SAMPLE_AMP,
            r: ENV_STEREO_SAMPLE_AMP
        };
        ENV_LONG_BLOCK_SAMPLES
    ];
    env.process_stereo(&mut ramp);

    // Close and feed another block — first sample should
    // be close to full amplitude (tail preserved), not 0.
    env.set_gate_open(false);
    let mut buf = vec![
        Stereo {
            l: ENV_STEREO_SAMPLE_AMP,
            r: ENV_STEREO_SAMPLE_AMP
        };
        ENV_SHORT_BLOCK_SAMPLES
    ];
    env.process_stereo(&mut buf);
    assert!(
        buf[0].l > 0.9,
        "first post-close sample should preserve the tail, got {}",
        buf[0].l
    );
}

/// Reset snaps back to the closed-gate state — used by
/// `RadioModule` on demod-mode change to prevent cross-
/// pipeline gain bleed.
#[test]
fn squelch_audio_envelope_reset_clears_gain() {
    use sdr_types::Stereo;
    let mut env = SquelchAudioEnvelope::new(ENV_TEST_SAMPLE_RATE_HZ).unwrap();
    env.set_gate_open(true);
    let mut buf = vec![
        Stereo {
            l: ENV_STEREO_SAMPLE_AMP,
            r: ENV_STEREO_SAMPLE_AMP
        };
        ENV_LONG_BLOCK_SAMPLES
    ];
    env.process_stereo(&mut buf);

    env.reset();
    // First post-reset block should be silent (gain back to
    // 0, target back to 0).
    let mut buf = vec![
        Stereo {
            l: ENV_STEREO_SAMPLE_AMP,
            r: ENV_STEREO_SAMPLE_AMP
        };
        ENV_SHORT_BLOCK_SAMPLES
    ];
    env.process_stereo(&mut buf);
    for s in &buf {
        assert!(s.l.abs() < ENV_SILENCE_EPSILON);
    }
}

/// `envelope_coefficient` pathological-input guards —
/// non-finite, zero, or negative rate / tau fall back to
/// instant-transition `1.0` so misconfiguration degrades to
/// the hard-gate behavior rather than panicking on divide-
/// by-zero OR poisoning the envelope with NaN / Inf.
#[test]
fn envelope_coefficient_handles_pathological_inputs() {
    let coeff = envelope_coefficient(SQUELCH_ATTACK_SECONDS, ENV_TEST_SAMPLE_RATE_HZ);
    assert!(coeff > 0.0 && coeff < 1.0);
    assert_eq!(envelope_coefficient(SQUELCH_ATTACK_SECONDS, 0.0), 1.0);
    assert_eq!(
        envelope_coefficient(SQUELCH_ATTACK_SECONDS, -ENV_TEST_SAMPLE_RATE_HZ),
        1.0
    );
    assert_eq!(envelope_coefficient(0.0, ENV_TEST_SAMPLE_RATE_HZ), 1.0);
    assert_eq!(
        envelope_coefficient(-SQUELCH_ATTACK_SECONDS, ENV_TEST_SAMPLE_RATE_HZ),
        1.0
    );
    // Non-finite guards: NaN and ±Inf on either input must
    // fall back to 1.0, not propagate into downstream
    // `envelope_gain` math where they'd poison every block.
    assert_eq!(envelope_coefficient(f32::NAN, ENV_TEST_SAMPLE_RATE_HZ), 1.0);
    assert_eq!(envelope_coefficient(SQUELCH_ATTACK_SECONDS, f32::NAN), 1.0);
    assert_eq!(
        envelope_coefficient(f32::INFINITY, ENV_TEST_SAMPLE_RATE_HZ),
        1.0
    );
    assert_eq!(
        envelope_coefficient(SQUELCH_ATTACK_SECONDS, f32::INFINITY),
        1.0
    );
}

/// `SquelchAudioEnvelope::new` must reject non-finite / non-
/// positive sample rates instead of silently degrading to a
/// hard gate — that's the exact pop behavior the type was
/// added to eliminate, so a misconfigured caller should get
/// a loud error rather than a silent regression.
#[test]
fn squelch_audio_envelope_new_rejects_invalid_sample_rates() {
    assert!(matches!(
        SquelchAudioEnvelope::new(0.0),
        Err(DspError::InvalidParameter(_))
    ));
    assert!(matches!(
        SquelchAudioEnvelope::new(-ENV_TEST_SAMPLE_RATE_HZ),
        Err(DspError::InvalidParameter(_))
    ));
    assert!(matches!(
        SquelchAudioEnvelope::new(f32::NAN),
        Err(DspError::InvalidParameter(_))
    ));
    assert!(matches!(
        SquelchAudioEnvelope::new(f32::INFINITY),
        Err(DspError::InvalidParameter(_))
    ));
    assert!(matches!(
        SquelchAudioEnvelope::new(f32::NEG_INFINITY),
        Err(DspError::InvalidParameter(_))
    ));
    // Positive rate accepted.
    assert!(SquelchAudioEnvelope::new(ENV_TEST_SAMPLE_RATE_HZ).is_ok());
}

/// `set_sample_rate` applies the same validation as `new`.
/// On rejection, the envelope's coefficients AND gain state
/// must be left untouched so a bad rate update doesn't
/// corrupt a working envelope. Warm up the gain to a non-
/// trivial value before the rejection calls so the gain-
/// preservation assertion actually exercises the contract
/// (a fresh envelope's gain is 0.0, which would trivially
/// equal itself after any no-op).
#[test]
fn squelch_audio_envelope_set_sample_rate_rejects_invalid_and_preserves_state() {
    use sdr_types::Stereo;
    let mut env = SquelchAudioEnvelope::new(ENV_TEST_SAMPLE_RATE_HZ).unwrap();
    // Open the gate and run one block so envelope_gain lands
    // somewhere nontrivially > 0.0 but < 1.0 — this is the
    // mid-transition state where a state-clobbering bug in
    // set_sample_rate would be most visible.
    env.set_gate_open(true);
    let mut warmup = vec![
        Stereo {
            l: ENV_STEREO_SAMPLE_AMP,
            r: ENV_STEREO_SAMPLE_AMP,
        };
        ENV_SHORT_BLOCK_SAMPLES
    ];
    env.process_stereo(&mut warmup);
    let gain_before = env.envelope_gain;
    let attack_before = env.attack_coeff;
    let release_before = env.release_coeff;

    // All five invalid cases must produce `InvalidParameter`.
    // ±Inf isn't trivially rejected by the `<= 0.0` clause
    // alone — it's only caught by the `is_finite` guard, so
    // including both directions pins the guard explicitly.
    assert!(matches!(
        env.set_sample_rate(f32::NAN),
        Err(DspError::InvalidParameter(_))
    ));
    assert!(matches!(
        env.set_sample_rate(f32::INFINITY),
        Err(DspError::InvalidParameter(_))
    ));
    assert!(matches!(
        env.set_sample_rate(f32::NEG_INFINITY),
        Err(DspError::InvalidParameter(_))
    ));
    assert!(matches!(
        env.set_sample_rate(0.0),
        Err(DspError::InvalidParameter(_))
    ));
    assert!(matches!(
        env.set_sample_rate(-ENV_TEST_SAMPLE_RATE_HZ),
        Err(DspError::InvalidParameter(_))
    ));

    // Coefficients AND gain must all still match the pre-
    // rejection snapshot — any of these drifting would mean
    // a rejected call silently mutated state.
    assert_eq!(env.attack_coeff, attack_before);
    assert_eq!(env.release_coeff, release_before);
    assert_eq!(env.envelope_gain, gain_before);

    // Valid update applies cleanly.
    assert!(env.set_sample_rate(2.0 * ENV_TEST_SAMPLE_RATE_HZ).is_ok());
}

/// #738 — the release ramp decays exponentially and never reaches
/// zero on its own; once it is inaudibly small the envelope snaps
/// to exactly zero so the listener gets true silence.
#[test]
fn squelch_audio_envelope_settles_to_exact_zero_after_release() {
    const RATE: f32 = 48_000.0;
    const BLOCK: usize = 480;
    let mut env = SquelchAudioEnvelope::new(RATE).unwrap();
    env.reset_to_open();
    env.set_gate_open(false);
    let mut buf = vec![sdr_types::Stereo { l: 1.0, r: 1.0 }; BLOCK];
    env.process_stereo(&mut buf);
    assert!(!env.settle_if_closed(), "still audibly ramping after 10 ms");
    assert!(
        buf[0].l > 0.5 && buf[BLOCK - 1].l < buf[0].l,
        "release ramps down"
    );
    for _ in 0..100 {
        let mut buf = vec![sdr_types::Stereo { l: 1.0, r: 1.0 }; BLOCK];
        env.process_stereo(&mut buf);
        if env.settle_if_closed() {
            break;
        }
    }
    assert!(env.settle_if_closed(), "must settle within 1 s");
    let mut buf = vec![sdr_types::Stereo { l: 1.0, r: 1.0 }; BLOCK];
    env.process_stereo(&mut buf);
    assert!(
        buf.iter().all(|s| s.l == 0.0 && s.r == 0.0),
        "exact zero once settled"
    );
    // Reopening leaves the settled state.
    env.set_gate_open(true);
    assert!(!env.settle_if_closed());
}
