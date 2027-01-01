use super::auto_squelch::NOISE_FLOOR_INITIAL_DB;
use super::*;
use rustfft::FftPlanner;

mod audio_envelope;
mod calibration;
mod fm_if_nr;
mod quiet_level;
mod static_limits;
mod static_noise;
mod visits;

/// The rate of the blocks in tests that do not depend on the time.
const ANY_RATE_HZ: f64 = 48_000.0;

fn power_squelch(level_db: f32) -> PowerSquelch {
    PowerSquelch::new(level_db, SampleRate::new(ANY_RATE_HZ).unwrap())
}

/// Minimum energy ratio for NR tone preservation test.
const MIN_ENERGY_RATIO: f32 = 0.05;

// Squelch dB regression constants: amplitude 0.1 → -20 dBFS.
const SQUELCH_REG_AMPLITUDE: f32 = 0.1;
const SQUELCH_REG_BLOCK_LEN: usize = 100;
const SQUELCH_REG_CLOSE_DB: f32 = -15.0;
const SQUELCH_REG_OPEN_DB: f32 = -25.0;

// --- Power Squelch tests ---

#[test]
fn test_squelch_opens_on_strong_signal() {
    let mut squelch = power_squelch(-30.0);
    let input = vec![Complex::new(1.0, 0.0); 100];
    let mut output = vec![Complex::default(); 100];
    squelch.process(&input, &mut output).unwrap();
    assert!(squelch.is_open(), "strong signal should open squelch");
    assert!(output[0].re > 0.0, "output should not be zeroed");
}

/// #734 — with IQ muting disabled the gate state is still tracked
/// but the block passes through, so a downstream stage can keep an
/// ungated copy and apply the mute itself.
#[test]
fn power_squelch_can_gate_without_muting() {
    const HIGH_THRESHOLD_DB: f32 = 10.0;
    const WEAK_AMPLITUDE: f32 = 0.001;
    let mut sq = power_squelch(HIGH_THRESHOLD_DB);
    sq.set_mute_closed(false);
    let input = vec![Complex::new(WEAK_AMPLITUDE, 0.0); 64];
    let mut output = vec![Complex::default(); 64];
    sq.process(&input, &mut output).unwrap();
    assert!(!sq.is_open(), "gate must still close on a weak block");
    assert_eq!(output, input, "closed gate must pass IQ through unmuted");
}

#[test]
fn test_squelch_closes_on_weak_signal() {
    let mut squelch = power_squelch(10.0); // very high threshold
    let input = vec![Complex::new(0.001, 0.0); 100];
    let mut output = vec![Complex::default(); 100];
    squelch.process(&input, &mut output).unwrap();
    assert!(!squelch.is_open(), "weak signal should close squelch");
    assert!(
        output[0].re.abs() < 1e-10,
        "output should be zeroed when squelch closed"
    );
}

/// Block size used by the #348 regression test. Arbitrary
/// small value — any power of two ≥ 16 produces the same
/// qualitative behavior; 128 is close to typical live DSP
/// audio block sizes.
const STUCK_RECOVERY_BLOCK_LEN: usize = 128;

/// The rate of those blocks: 50 per second.
const STUCK_RECOVERY_RATE_HZ: f64 = 6_400.0;

/// Number of post-settle blocks to drive through a persistent strong
/// carrier: a second more than the 120 s after which an open gate is
/// taken for stuck.
const STUCK_RECOVERY_BLOCKS: usize = 121 * 50;

/// Minimum noise-floor climb (dB) that the recovery must produce
/// over `STUCK_RECOVERY_BLOCKS` of persistent signal. Far below
/// the 55 dB between the settled floor and the carrier.
const STUCK_RECOVERY_MIN_CLIMB_DB: f32 = 10.0;

/// Signal amplitude used as the "persistent carrier" in the
/// stuck-open scenario. 0.1 → -20 dB, comfortably above any
/// reasonable noise floor.
const STUCK_RECOVERY_CARRIER_AMPLITUDE: f32 = 0.1;

/// Signal amplitude used as "silence" in the recovery-then-
/// close assertion. Well below the floor after recovery.
const STUCK_RECOVERY_SILENCE_AMPLITUDE: f32 = 0.000_01;

/// Number of silence blocks to drive after the recovery
/// to verify the gate closes. Order-of-magnitude matches
/// `NOISE_FLOOR_SETTLE_BLOCKS` so we're not timing-sensitive.
const STUCK_RECOVERY_SILENCE_BLOCKS: usize = 50;

/// Manual squelch threshold the stuck-recovery test uses
/// when constructing `PowerSquelch::new`. The test switches
/// to auto-squelch immediately so the manual value is
/// irrelevant to the behavior under test — kept as a
/// constant to avoid a bare `-60.0` in the body.
const STUCK_RECOVERY_IDLE_LEVEL_DB: f32 = -60.0;

#[test]
fn test_auto_squelch_recovers_from_overshoot_settle() {
    // Regression for issue #348.
    //
    // Scenario: user enables auto-squelch while a strong
    // carrier is on the channel, and the settled floor is
    // far from the carrier level. Nothing is learned while
    // the gate is open, so without a limit the gate would
    // stay open forever.
    //
    // This test: enable auto-squelch with strong signal
    // throughout the settle window, then keep the same
    // signal running past the limit. Assert that the gate
    // closes on it, that `noise_floor_db` has climbed toward
    // the signal level, and that a subsequent drop below
    // the original floor leaves the gate closed.
    let rate = SampleRate::new(STUCK_RECOVERY_RATE_HZ).unwrap();
    let mut squelch = PowerSquelch::new(STUCK_RECOVERY_IDLE_LEVEL_DB, rate);
    squelch.set_auto_squelch(true);
    squelch.set_carrier_expected(true);

    let strong =
        vec![Complex::new(STUCK_RECOVERY_CARRIER_AMPLITUDE, 0.0); STUCK_RECOVERY_BLOCK_LEN];
    let mut out = vec![Complex::default(); STUCK_RECOVERY_BLOCK_LEN];

    // Drive the settle window; capture the post-settle floor.
    for _ in 0..NOISE_FLOOR_SETTLE_BLOCKS {
        squelch.process(&strong, &mut out).unwrap();
    }
    let floor_after_settle = squelch.noise_floor_db();
    assert!(
        squelch.is_open(),
        "strong signal must open the gate during / after settle"
    );

    // Now STUCK_RECOVERY_BLOCKS of the same strong signal.
    for _ in 0..STUCK_RECOVERY_BLOCKS {
        squelch.process(&strong, &mut out).unwrap();
    }
    assert!(
        !squelch.is_open(),
        "a carrier that never goes away must not hold the gate open"
    );
    let floor_after_recovery = squelch.noise_floor_db();

    let climb_db = floor_after_recovery - floor_after_settle;
    assert!(
        climb_db > STUCK_RECOVERY_MIN_CLIMB_DB,
        "stuck-recovery must pull noise_floor up under persistent signal; \
         observed climb of only {climb_db:.2} dB \
         ({floor_after_settle:.2} dB → {floor_after_recovery:.2} dB) (#348)"
    );

    // Drop the signal well below the new floor.
    let silence =
        vec![Complex::new(STUCK_RECOVERY_SILENCE_AMPLITUDE, 0.0); STUCK_RECOVERY_BLOCK_LEN];
    for _ in 0..STUCK_RECOVERY_SILENCE_BLOCKS {
        squelch.process(&silence, &mut out).unwrap();
    }
    assert!(
        !squelch.is_open(),
        "after recovery + silence the gate must stay closed"
    );
}

#[test]
fn test_squelch_empty_input() {
    let mut squelch = power_squelch(-50.0);
    let input: &[Complex] = &[];
    let mut output: Vec<Complex> = vec![];
    let count = squelch.process(input, &mut output).unwrap();
    assert_eq!(count, 0);
    assert!(!squelch.is_open());
}

#[test]
fn test_squelch_db_scale_regression() {
    // Pin the 20*log10(amplitude) scale: amplitude 0.1 → -20 dBFS.
    // A threshold at -15 dB should close, -25 dB should open.
    let input = vec![Complex::new(SQUELCH_REG_AMPLITUDE, 0.0); SQUELCH_REG_BLOCK_LEN];

    let mut squelch_close = power_squelch(SQUELCH_REG_CLOSE_DB);
    let mut output = vec![Complex::default(); SQUELCH_REG_BLOCK_LEN];
    squelch_close.process(&input, &mut output).unwrap();
    assert!(
        !squelch_close.is_open(),
        "amplitude 0.1 (-20 dB) should be below -15 dB threshold"
    );

    let mut squelch_open = power_squelch(SQUELCH_REG_OPEN_DB);
    squelch_open.process(&input, &mut output).unwrap();
    assert!(
        squelch_open.is_open(),
        "amplitude 0.1 (-20 dB) should be above -25 dB threshold"
    );
}

// --- Noise Blanker tests ---

#[test]
fn test_blanker_new_invalid() {
    assert!(NoiseBlanker::new(0.0, 5.0).is_err());
    assert!(NoiseBlanker::new(1.0, 5.0).is_err());
    assert!(NoiseBlanker::new(0.1, 0.5).is_err()); // level < 1.0
    assert!(NoiseBlanker::new(f32::NAN, 5.0).is_err());
    assert!(NoiseBlanker::new(0.1, f32::NAN).is_err());
}

#[test]
fn test_blanker_passes_normal_signal() {
    let mut nb = NoiseBlanker::new(0.1, 10.0).unwrap();
    let input = vec![Complex::new(1.0, 0.0); 500];
    let mut output = vec![Complex::default(); 500];
    nb.process(&input, &mut output).unwrap();
    // Normal signal should pass through mostly unchanged
    let last = output[499];
    assert!(last.re > 0.5, "normal signal should pass, got {}", last.re);
}

#[test]
fn test_blanker_attenuates_spike() {
    let mut nb = NoiseBlanker::new(0.01, 3.0).unwrap();
    // Settle the amplitude tracker
    let normal = vec![Complex::new(1.0, 0.0); 1000];
    let mut out = vec![Complex::default(); 1000];
    nb.process(&normal, &mut out).unwrap();
    // Now inject a spike
    let mut spike_input = vec![Complex::new(1.0, 0.0); 100];
    spike_input[50] = Complex::new(100.0, 0.0); // huge spike
    let mut spike_out = vec![Complex::default(); 100];
    nb.process(&spike_input, &mut spike_out).unwrap();
    // The spike should be attenuated
    assert!(
        spike_out[50].re < 50.0,
        "spike should be attenuated, got {}",
        spike_out[50].re
    );
}

#[test]
fn test_blanker_skips_ema_on_zero_samples() {
    let mut nb = NoiseBlanker::new(0.5, 3.0).unwrap();
    // Settle the EMA with a known amplitude.
    let normal = vec![Complex::new(1.0, 0.0); 100];
    let mut out = vec![Complex::default(); 100];
    nb.process(&normal, &mut out).unwrap();
    let amp_before = nb.amp;

    // Feed zero samples — EMA should NOT decay.
    let zeros = vec![Complex::default(); 100];
    nb.process(&zeros, &mut out).unwrap();
    assert!(
        (nb.amp - amp_before).abs() < 1e-6,
        "EMA should not change on zero samples, was {amp_before}, now {}",
        nb.amp
    );
}

#[test]
fn test_blanker_reset() {
    let mut nb = NoiseBlanker::new(0.1, 5.0).unwrap();
    let input = vec![Complex::new(10.0, 0.0); 100];
    let mut output = vec![Complex::default(); 100];
    nb.process(&input, &mut output).unwrap();
    nb.reset();
    assert!(
        (nb.amp - 1.0).abs() < 1e-6,
        "after reset, amp should be 1.0"
    );
}

#[test]
fn test_buffer_too_small() {
    let mut squelch = power_squelch(-50.0);
    let input = [Complex::default(); 10];
    let mut output = [Complex::default(); 5];
    assert!(squelch.process(&input, &mut output).is_err());
}

// --- Auto-squelch tests ---

// Auto-squelch test constants.
const AUTO_SETTLE_ITERS: usize = 200;
const TEST_BLOCK_LEN: usize = 100;
const NOISE_AMP: f32 = 0.001;
const STRONG_AMP: f32 = 1.0;
const BORDERLINE_AMP: f32 = 0.003;

// Manual squelch thresholds used by the rearm tests. The two
// constants are NOT interchangeable — they're deliberately
// picked at different points on the dB scale.
//
/// "Effectively open" manual threshold versus the expected
/// noise amplitude — used by the enabled-rearm test so the
/// process loop always exercises the auto-squelch logic
/// rather than short-circuiting on the manual gate.
const REARM_MANUAL_FLOOR_DB: f32 = -100.0;
/// Manual threshold used specifically by the
/// rearm-while-disabled test. Intentionally sits between
/// `NOISE_AMP` and `NOISE_FLOOR_INITIAL_DB` so
/// "disabled squelch" is unambiguously distinct from
/// "enabled and settled at the floor" — protects the test
/// against accidentally passing if a future edit makes the
/// disabled path mirror the enabled-at-sentinel state.
const REARM_DISABLED_MANUAL_DB: f32 = -50.0;
/// Minimum rise above `NOISE_FLOOR_INITIAL_DB` (dB) that counts
/// as "the EMA converged off the sentinel" — used to confirm
/// the settle loop actually moved the floor before we re-arm.
const REARM_SETTLED_MARGIN_DB: f32 = 1.0;

#[test]
fn auto_squelch_ready_only_after_first_threshold_decision() {
    // Quiet enough for the capped floor estimate to converge during warmup.
    const QUIET_AMPLITUDE: f32 = 1e-4;
    let mut squelch = power_squelch(REARM_DISABLED_MANUAL_DB);
    assert!(squelch.is_ready());
    squelch.set_auto_squelch(true);
    assert!(!squelch.is_ready());
    let quiet = [Complex::new(QUIET_AMPLITUDE, 0.0); TEST_BLOCK_LEN];
    let mut output = [Complex::default(); TEST_BLOCK_LEN];
    for _ in 0..NOISE_FLOOR_SETTLE_BLOCKS {
        squelch.process(&quiet, &mut output).unwrap();
        assert!(squelch.is_open());
        assert!(!squelch.is_ready());
    }

    squelch.process(&[], &mut output).unwrap();
    squelch
        .process(&[Complex::new(f32::NAN, 0.0)], &mut output)
        .unwrap();
    assert!(!squelch.is_ready());
    squelch.process(&quiet, &mut output).unwrap();
    assert!(squelch.is_ready());
    assert!(!squelch.is_open());

    squelch.rearm_auto_squelch();
    assert!(!squelch.is_ready());
    squelch.set_auto_squelch(false);
    assert!(squelch.is_ready());
}

#[test]
fn test_auto_squelch_tracks_noise_floor() {
    let mut squelch = power_squelch(-100.0);
    squelch.set_auto_squelch(true);
    assert!(squelch.auto_squelch_enabled());

    // Feed many blocks of low-level noise to settle the noise floor estimate.
    let noise = vec![Complex::new(NOISE_AMP, 0.0); TEST_BLOCK_LEN];
    let mut output = vec![Complex::default(); 100];
    for _ in 0..AUTO_SETTLE_ITERS {
        squelch.process(&noise, &mut output).unwrap();
    }

    // Noise floor should have settled near the noise level (-60 dBFS for 0.001).
    let floor = squelch.noise_floor_db();
    assert!(
        floor > -70.0 && floor < -50.0,
        "noise floor should be near -60 dB, got {floor}"
    );
}

/// #775 — a non-finite sample must not poison the noise-floor
/// tracker: `+inf` pinned `noise_floor_db` at `+inf` (absorbing,
/// gate closed on every frequency until restart) and NaN dragged
/// it to ≈ −757 dB during settling. Such a block closes the gate
/// and is otherwise ignored.
#[test]
fn test_auto_squelch_ignores_non_finite_blocks() {
    let mut squelch = power_squelch(-100.0);
    squelch.set_auto_squelch(true);
    let noise = vec![Complex::new(NOISE_AMP, 0.0); TEST_BLOCK_LEN];
    let mut output = vec![Complex::default(); TEST_BLOCK_LEN];
    for _ in 0..AUTO_SETTLE_ITERS {
        squelch.process(&noise, &mut output).unwrap();
    }
    let settled = squelch.noise_floor_db();

    for bad in [f32::INFINITY, f32::NAN] {
        let mut block = noise.clone();
        block[TEST_BLOCK_LEN / 2] = Complex::new(bad, 0.0);
        squelch.process(&block, &mut output).unwrap();
        assert!(!squelch.is_open(), "a non-finite block closes the gate");
        assert_eq!(
            squelch.noise_floor_db(),
            settled,
            "noise floor must ignore a block containing {bad}"
        );
        assert!(output.iter().all(|s| s.re == 0.0 && s.im == 0.0));
    }

    // The tracker keeps working afterwards: a strong signal opens.
    let signal = vec![Complex::new(STRONG_AMP, 0.0); TEST_BLOCK_LEN];
    squelch.process(&signal, &mut output).unwrap();
    assert!(
        squelch.is_open(),
        "should open on strong signal after a bad block"
    );
}

#[test]
fn test_auto_squelch_opens_on_signal() {
    let mut squelch = power_squelch(-100.0);
    squelch.set_auto_squelch(true);

    // Settle noise floor with weak signal.
    let noise = vec![Complex::new(NOISE_AMP, 0.0); TEST_BLOCK_LEN];
    let mut output = vec![Complex::default(); 100];
    for _ in 0..AUTO_SETTLE_ITERS {
        squelch.process(&noise, &mut output).unwrap();
    }
    assert!(!squelch.is_open(), "should be closed on noise-only");

    // Inject a strong signal — should open.
    let signal = vec![Complex::new(STRONG_AMP, 0.0); TEST_BLOCK_LEN];
    squelch.process(&signal, &mut output).unwrap();
    assert!(squelch.is_open(), "should open on strong signal");
}

#[test]
fn test_auto_squelch_hysteresis() {
    let mut squelch = power_squelch(-100.0);
    squelch.set_auto_squelch(true);

    // Settle noise floor.
    let noise = vec![Complex::new(NOISE_AMP, 0.0); TEST_BLOCK_LEN];
    let mut output = vec![Complex::default(); 100];
    for _ in 0..AUTO_SETTLE_ITERS {
        squelch.process(&noise, &mut output).unwrap();
    }

    // Open squelch with a strong signal.
    let strong = vec![Complex::new(STRONG_AMP, 0.0); TEST_BLOCK_LEN];
    squelch.process(&strong, &mut output).unwrap();
    assert!(squelch.is_open());

    // A borderline signal just above the close margin should stay open
    // (hysteresis: close margin is lower than open margin).
    // Noise floor is ~-60 dB, close margin is +6 dB = -54 dB.
    // Amplitude of 0.003 ≈ -50.5 dB, which is above -54 dB.
    let borderline = vec![Complex::new(BORDERLINE_AMP, 0.0); TEST_BLOCK_LEN];
    squelch.process(&borderline, &mut output).unwrap();
    assert!(
        squelch.is_open(),
        "borderline signal should keep squelch open due to hysteresis"
    );
}

#[test]
fn test_auto_squelch_ignores_manual_level() {
    let mut squelch = power_squelch(100.0); // impossibly high manual threshold
    squelch.set_auto_squelch(true);

    // Settle noise floor.
    let noise = vec![Complex::new(NOISE_AMP, 0.0); TEST_BLOCK_LEN];
    let mut output = vec![Complex::default(); 100];
    for _ in 0..AUTO_SETTLE_ITERS {
        squelch.process(&noise, &mut output).unwrap();
    }

    // Strong signal should still open despite manual level of 100 dB.
    let strong = vec![Complex::new(STRONG_AMP, 0.0); TEST_BLOCK_LEN];
    squelch.process(&strong, &mut output).unwrap();
    assert!(squelch.is_open(), "auto-squelch should ignore manual level");
}

#[test]
fn test_auto_squelch_disable_reverts_to_manual() {
    let mut squelch = power_squelch(100.0); // impossibly high manual threshold
    squelch.set_auto_squelch(true);

    // Settle noise floor and open with signal.
    let noise = vec![Complex::new(NOISE_AMP, 0.0); TEST_BLOCK_LEN];
    let mut output = vec![Complex::default(); 100];
    for _ in 0..AUTO_SETTLE_ITERS {
        squelch.process(&noise, &mut output).unwrap();
    }
    let strong = vec![Complex::new(STRONG_AMP, 0.0); TEST_BLOCK_LEN];
    squelch.process(&strong, &mut output).unwrap();
    assert!(squelch.is_open());

    // Disable auto-squelch — should revert to manual 100 dB threshold.
    squelch.set_auto_squelch(false);
    squelch.process(&strong, &mut output).unwrap();
    assert!(
        !squelch.is_open(),
        "with auto-squelch off, manual 100 dB threshold should close squelch"
    );
}

#[test]
fn test_rearm_auto_squelch_resets_floor_without_toggling_enabled() {
    // Repros the core condition of issue #374: auto-squelch
    // settles on band A's floor, we retune to band B, and
    // without a re-arm the stale floor drives wrong open/close
    // decisions. `rearm_auto_squelch` should reset the floor
    // back to the initial sentinel so the next block starts
    // re-converging from scratch — while leaving
    // `auto_squelch_enabled` untouched.
    let mut squelch = power_squelch(REARM_MANUAL_FLOOR_DB);
    squelch.set_auto_squelch(true);

    // Settle band A's noise floor via repeated blocks.
    let noise = vec![Complex::new(NOISE_AMP, 0.0); TEST_BLOCK_LEN];
    let mut output = vec![Complex::default(); TEST_BLOCK_LEN];
    for _ in 0..AUTO_SETTLE_ITERS {
        squelch.process(&noise, &mut output).unwrap();
    }
    let settled_floor = squelch.noise_floor_db();
    assert!(
        settled_floor > NOISE_FLOOR_INITIAL_DB + REARM_SETTLED_MARGIN_DB,
        "sanity: noise floor should have converged above the sentinel (got {settled_floor})",
    );
    assert!(squelch.auto_squelch_enabled());

    squelch.rearm_auto_squelch();

    // Floor is back to the sentinel; auto-squelch stays on.
    assert!(
        (squelch.noise_floor_db() - NOISE_FLOOR_INITIAL_DB).abs() < f32::EPSILON,
        "rearm should reset noise_floor_db to NOISE_FLOOR_INITIAL_DB (got {})",
        squelch.noise_floor_db()
    );
    assert!(
        squelch.auto_squelch_enabled(),
        "rearm must not flip the enabled state"
    );
}

#[test]
fn test_rearm_auto_squelch_is_no_op_when_disabled() {
    // When auto-squelch is off, the noise_floor_db field is
    // unused (manual threshold drives decisions). Re-arming
    // should not touch the floor or flip any other state
    // either — cheap guard against a future edit making
    // rearm quietly enable auto-squelch behind the user's
    // back.
    //
    // We deliberately drive the floor *off* the sentinel
    // before disabling — if we started the disabled test
    // with the floor still at `NOISE_FLOOR_INITIAL_DB`, a
    // buggy implementation that unconditionally resets to
    // sentinel would false-pass (sentinel → sentinel). The
    // pre-rearm assertion below enforces this precondition.
    let mut squelch = power_squelch(REARM_DISABLED_MANUAL_DB);
    squelch.set_auto_squelch(true);
    let noise = vec![Complex::new(NOISE_AMP, 0.0); TEST_BLOCK_LEN];
    let mut output = vec![Complex::default(); TEST_BLOCK_LEN];
    for _ in 0..AUTO_SETTLE_ITERS {
        squelch.process(&noise, &mut output).unwrap();
    }
    // `set_auto_squelch(false)` only flips the flag — it does
    // not touch the settled floor estimate, which is exactly
    // the state we want to snapshot for the "rearm is a no-op
    // when disabled" check.
    squelch.set_auto_squelch(false);
    assert!(!squelch.auto_squelch_enabled());
    let floor_before = squelch.noise_floor_db();
    assert!(
        (floor_before - NOISE_FLOOR_INITIAL_DB).abs() > REARM_SETTLED_MARGIN_DB,
        "precondition: floor should differ from the sentinel before the \
         disabled rearm call (got {floor_before}) — without this, a buggy \
         unconditional-reset would false-pass the final assertion"
    );

    squelch.rearm_auto_squelch();

    assert!(
        !squelch.auto_squelch_enabled(),
        "rearm must not enable auto-squelch"
    );
    assert!(
        (squelch.noise_floor_db() - floor_before).abs() < f32::EPSILON,
        "rearm should leave noise_floor_db untouched when disabled"
    );
}
