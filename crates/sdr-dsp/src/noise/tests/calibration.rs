//! Regression cases for the first measured auto-squelch decision (#1172).
use super::*;

/// Noise at a set level. The next sample does not depend on the block length.
pub(super) struct Background(u32);

impl Background {
    pub(super) fn new() -> Self {
        Self::from_seed(0x452f_3d90)
    }

    pub(super) fn from_seed(seed: u32) -> Self {
        Self(seed)
    }

    fn component(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let [a, b, ..] = self.0.to_be_bytes();
        f32::from(i16::from_be_bytes([a, b]))
    }

    pub(super) fn fill(&mut self, input: &mut [Complex], db: f32) {
        // Mean magnitude of two independent uniform components is ~0.765.
        let scale = 10_f32.powf(db / 20.0) / (0.765 * 32_768.0);
        for sample in input {
            *sample = Complex::new(self.component() * scale, self.component() * scale);
        }
    }
}

fn automatic() -> PowerSquelch {
    let mut gate = power_squelch(-40.0);
    gate.set_auto_squelch(true);
    gate
}

fn noise_only(gate: &mut PowerSquelch, db: f32, block_len: usize, blocks: u32) -> (f32, u32) {
    let mut noise = Background::new();
    let mut input = vec![Complex::default(); block_len];
    let mut output = input.clone();
    let mut floor = f32::NAN;
    let mut opened = 0;
    for block in 1..=blocks {
        noise.fill(&mut input, db);
        gate.process(&input, &mut output).unwrap();
        assert_eq!(gate.is_ready(), block > NOISE_FLOOR_SETTLE_BLOCKS);
        if block == NOISE_FLOOR_SETTLE_BLOCKS + 1 {
            floor = gate.diagnostic_snapshot().noise_floor_db;
        }
        if gate.is_ready() && gate.is_open() {
            opened += 1;
        }
    }
    (floor, opened)
}

#[test]
fn stationary_noise_is_closed_from_the_first_ready_block() {
    let results = [-70.0, -56.0, -50.0, -30.0].map(|db| {
        let (floor, opened) = noise_only(&mut automatic(), db, 480, 1500);
        (db, floor, opened)
    });
    for (db, floor, opened) in results {
        assert_eq!(opened, 0, "level, floor and open blocks: {results:?}");
        assert!((floor - db).abs() < 1.0, "{results:?}");
    }
}

#[test]
fn rearming_on_a_louder_or_quieter_band_measures_that_band() {
    for len in [1, 4, 16, 48, 128, 960] {
        let mut gate = automatic();
        for db in [-85.0, -45.0, -75.0] {
            gate.rearm_auto_squelch();
            let (floor, opened) = noise_only(&mut gate, db, len, 180);
            assert_eq!(opened, 0, "{len} samples, {db} dB, {floor} dB floor");
            assert!(
                (floor - db).abs() < 1.0,
                "{len} samples, {db} dB, {floor} dB floor"
            );
        }
    }
}

#[test]
fn retune_clears_partial_windows_and_bad_reads_do_not_advance_them() {
    let mut gate = automatic();
    let mut clean = automatic();
    let mut noise = Background::new();
    let mut input = [Complex::default()];
    let mut output = input;
    for _ in 1..NOISE_FLOOR_SETTLE_BLOCKS {
        noise.fill(&mut input, -20.0);
        gate.process(&input, &mut output).unwrap();
    }
    gate.rearm_auto_squelch();
    for _ in 0..=NOISE_FLOOR_SETTLE_BLOCKS {
        gate.process(&[], &mut output).unwrap();
        gate.process(&[Complex::new(f32::INFINITY, 0.0)], &mut output)
            .unwrap();
        noise.fill(&mut input, -50.0);
        gate.process(&input, &mut output).unwrap();
        clean.process(&input, &mut output).unwrap();
        assert_eq!(gate.is_ready(), clean.is_ready());
        assert_eq!(gate.is_open(), clean.is_open());
        assert_eq!(
            gate.noise_floor_db().to_bits(),
            clean.noise_floor_db().to_bits()
        );
    }
}

fn check_call(start: usize, end: usize) {
    let mut gate = automatic();
    let mut noise = Background::new();
    let mut input = [Complex::default(); 480];
    let mut output = input;
    for block in 0..100 {
        noise.fill(&mut input, -50.0);
        let call = (start..end).contains(&block);
        if call {
            for sample in &mut input {
                sample.re += 0.02;
            }
        }
        gate.process(&input, &mut output).unwrap();
        if gate.is_ready() {
            assert_eq!(gate.is_open(), call, "call {start}..{end}, block {block}");
            if call {
                assert_eq!(output, input);
            } else {
                assert_eq!(output, [Complex::default(); 480]);
            }
        }
    }
}

#[test]
fn calls_present_at_startup_or_arriving_later_open_and_release_in_one_block() {
    for start in [0, 25, 45, 55] {
        check_call(start, 85);
    }
}

#[test]
fn a_burst_during_calibration_does_not_leave_the_gate_open() {
    check_call(40, 50);
}

#[test]
fn am_carrier_survives_calibration_at_startup_and_after_retuning() {
    use std::f32::consts::TAU;

    let mut gate = automatic();
    let mut noise = Background::new();
    let mut input = [Complex::default(); 480];
    let mut output = input;
    // A 1 kHz tone at 50% modulation on a centered carrier, then
    // deeper modulation with a small tuning error and arbitrary phase.
    for (depth, offset) in [(0.5, 0.0), (0.85, 137.0)] {
        if offset != 0.0 {
            gate.rearm_auto_squelch();
        }
        for block in 0..100_u16 {
            noise.fill(&mut input, -50.0);
            let active = block < 90;
            if active {
                let mut phase = f32::from(block) * TAU / 100.0;
                for sample in &mut input {
                    let envelope = 0.05 * (1.0 + depth * (1_000.0 * phase).sin());
                    let (q, i) = (offset * phase + 0.7).sin_cos();
                    *sample += Complex::new(i, q) * envelope;
                    phase += TAU / 48_000.0;
                }
            }
            gate.process(&input, &mut output).unwrap();
            if gate.is_ready() {
                assert_eq!(gate.is_open(), active, "depth {depth}, block {block}");
                if active {
                    assert_eq!(output, input);
                }
            }
        }
        assert!(gate.is_ready());
    }
}
