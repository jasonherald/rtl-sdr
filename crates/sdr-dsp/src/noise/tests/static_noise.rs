//! An open gate that passes nothing but static closes within seconds, in a
//! mode whose signals have a carrier (#1246).
use super::super::static_noise::StaticStretch;
use super::calibration::Background;
use super::quiet_level::*;
use super::*;
use std::f32::consts::TAU;

/// Above the open margin.
const LOUDER_DB: f32 = 15.0;
const STATIC_SECONDS: f64 = 3.0;
/// A block of the slowest receiver, and the pieces that time is cut into.
const SLACK_SECONDS: f64 = 0.2;

impl Channel {
    /// In a mode like SSB.
    fn without_carrier(blocks_per_second: usize) -> Self {
        let mut channel = Self::quiet(blocks_per_second);
        channel.gate.set_carrier_expected(false);
        channel
    }

    fn blocks(&self, seconds: usize) -> usize {
        seconds * RATE_HZ / self.block_len
    }

    /// Of a stretch that starts with the gate opening.
    #[track_caller]
    fn assert_open_for_static_seconds(&self, gate: &[bool]) {
        self.assert_open_for(STATIC_SECONDS, gate);
    }

    #[track_caller]
    fn assert_open_for(&self, wanted: f64, gate: &[bool]) {
        let open = gate.iter().take_while(|&&is| is).count();
        let seconds = (open * self.block_len) as f64 / RATE_HZ as f64;
        assert!(
            (seconds - wanted).abs() <= SLACK_SECONDS,
            "open for {seconds} s in blocks of {}",
            self.block_len
        );
        assert!(all(&gate[open..], false), "opened again");
    }
}

/// A voice by its time in seconds, from -1 to 1, with pauses. Here and below
/// every frequency has a whole number of cycles in two seconds, see [`time`].
fn voice(t: f32) -> f32 {
    let syllable = (TAU * 1.5 * t).sin().max(0.0);
    syllable * (0.6 * (TAU * 350.0 * t).sin() + 0.4 * (TAU * 1_130.0 * t).sin())
}

fn from_polar(amplitude: f32, phase: f32) -> Complex {
    let (sin, cos) = phase.sin_cos();
    Complex::new(amplitude * cos, amplitude * sin)
}

fn amplitude(above_db: f32) -> f32 {
    10_f32.powf((QUIET_DB + above_db) / 20.0)
}

/// Tuned a little off, as every call is.
const OFFSET_HZ: f32 = 137.0;

fn fm(above_db: f32) -> impl Fn(f32) -> Complex {
    move |t| from_polar(amplitude(above_db), TAU * OFFSET_HZ * t + 4.0 * voice(t))
}

fn am(above_db: f32) -> impl Fn(f32) -> Complex {
    move |t| {
        let envelope = amplitude(above_db) * (1.0 + 0.9 * voice(t));
        from_polar(envelope, TAU * OFFSET_HZ * t)
    }
}

// --- Static ---

#[test]
fn a_background_that_jumps_up_closes_the_gate_within_seconds() {
    for blocks_per_second in BLOCK_RATES {
        let mut channel = Channel::quiet(blocks_per_second);
        let louder = channel.hear(20, noise(QUIET_DB + LOUDER_DB));
        channel.assert_open_for_static_seconds(&louder);
        channel.assert_floor(QUIET_DB + LOUDER_DB);
    }
}

#[test]
fn a_background_that_returns_after_a_dip_closes_the_gate_within_seconds() {
    const DIP_DB: f32 = QUIET_DB - 15.0;
    const NO_SAMPLES_DB: f32 = f32::NEG_INFINITY;
    for blocks_per_second in BLOCK_RATES {
        for (tenths, dip_db) in [(20, DIP_DB), (15, NO_SAMPLES_DB)] {
            let mut channel = Channel::quiet(blocks_per_second);
            let dip = channel.hear_blocks(tenths * blocks_per_second / 10, noise(dip_db));
            assert!(all(&dip, false));
            let back = channel.hear(20, noise(QUIET_DB));
            channel.assert_open_for_static_seconds(&back);
            channel.assert_floor(QUIET_DB);
        }
    }
}

#[test]
fn interference_that_comes_and_goes_is_heard_for_seconds_each_time() {
    const INTERFERENCE_DB: f32 = 12.0;
    for blocks_per_second in BLOCK_RATES {
        let mut channel = Channel::quiet(blocks_per_second);
        for _ in 0..5 {
            let louder = channel.hear(30, noise(QUIET_DB + INTERFERENCE_DB));
            channel.assert_open_for_static_seconds(&louder);
            assert!(all(&channel.hear(30, noise(QUIET_DB)), false));
        }
    }
}

/// The channel filter leaves fewer independent samples in a short block, so
/// that its envelope is steady by chance now and then.
#[test]
fn filtered_static_is_static() {
    const TAPS: usize = 4;
    for blocks_per_second in BLOCK_RATES {
        let mut channel = Channel::quiet(blocks_per_second);
        let mut source = Background::new();
        let mut taps = [Complex::default(); TAPS];
        let mut next = 0;
        let filtered = channel.hear_signal(channel.blocks(20), QUIET_DB, |_| {
            // The sum of four has twice the amplitude of one.
            source.fill(&mut taps[next..=next], QUIET_DB + LOUDER_DB - 6.0);
            next = (next + 1) % TAPS;
            taps.iter().fold(Complex::default(), |sum, &tap| sum + tap)
        });
        channel.assert_open_for_static_seconds(&filtered);
    }
}

/// Settling holds the gate open, and the close margin goes on with that.
#[test]
fn a_background_a_little_louder_than_the_settled_level_closes_the_gate_within_seconds() {
    // Between the margins, and no short block falls below the close margin.
    const BETWEEN_THE_MARGINS_DB: f32 = 9.0;
    for blocks_per_second in BLOCK_RATES {
        let mut channel = Channel::settling_ended(blocks_per_second);
        let after = channel.hear(20, noise(QUIET_DB + BETWEEN_THE_MARGINS_DB));
        channel.assert_open_for_static_seconds(&after);
    }
}

// --- Calls ---

#[test]
fn a_call_with_a_carrier_keeps_the_gate_open() {
    const MINUTE: usize = 60;
    for blocks_per_second in BLOCK_RATES {
        for above_db in [15.0, 40.0] {
            let mut channel = Channel::quiet(blocks_per_second);
            let blocks = channel.blocks(MINUTE);
            for during in [
                channel.hear_signal(blocks, QUIET_DB, fm(above_db)),
                channel.hear_signal(blocks, QUIET_DB, am(above_db)),
            ] {
                let open = during.iter().filter(|&&is| is).count();
                assert_eq!(open, blocks, "{above_db} dB, {blocks_per_second} blocks/s");
                assert!(all(&channel.hear(5, noise(QUIET_DB)), false));
            }
        }
    }
}

#[test]
fn a_carrier_that_never_goes_away_is_heard_for_two_minutes() {
    for blocks_per_second in BLOCK_RATES {
        let mut channel = Channel::quiet(blocks_per_second);
        assert!(all(&channel.hear(STUCK_SECONDS, call(CALL_DB)), true));
        assert!(all(&channel.hear(5, call(CALL_DB)), false));
    }
}

#[test]
fn a_closed_gate_starts_the_count_of_static_again() {
    let mut channel = Channel::quiet(USUAL);
    let louder = noise(QUIET_DB + LOUDER_DB);
    assert!(all(&channel.hear(2, louder), true));
    assert!(all(&channel.hear_blocks(1, noise(QUIET_DB)), false));
    let after = channel.hear(10, louder);
    channel.assert_open_for_static_seconds(&after);
}

#[test]
fn a_carrier_starts_the_count_of_static_again() {
    for blocks_per_second in BLOCK_RATES {
        let mut channel = Channel::quiet(blocks_per_second);
        let louder = noise(QUIET_DB + LOUDER_DB);
        for _ in 0..3 {
            assert!(all(&channel.hear(2, louder), true));
            // Long enough to hold one window from end to end.
            let moment = blocks_per_second.div_ceil(10);
            let carrier = channel.hear_signal(moment, QUIET_DB, fm(CALL_DB));
            assert!(all(&carrier, true));
        }
        let after = channel.hear(10, louder);
        channel.assert_open_for_static_seconds(&after);
    }
}

/// The pauses of a voice show the bare carrier. This one has none.
#[test]
fn an_am_tone_without_a_pause_keeps_the_gate_open() {
    let tone = |t: f32| {
        let envelope = 1.0 + 0.9 * (TAU * 1_000.0 * t).sin();
        from_polar(amplitude(CALL_DB) * envelope, TAU * OFFSET_HZ * t)
    };
    for blocks_per_second in BLOCK_RATES {
        let mut channel = Channel::quiet(blocks_per_second);
        let during = channel.hear_signal(channel.blocks(10), QUIET_DB, tone);
        assert!(all(&during, true), "{blocks_per_second} blocks/s");
    }
}

// --- Where no carrier is expected ---

/// The guard for a stuck gate, where there is no carrier to look for.
const WITHOUT_CARRIER_SECONDS: f64 = 10.0;

#[test]
fn without_a_carrier_to_expect_static_is_heard_for_ten_seconds() {
    for blocks_per_second in BLOCK_RATES {
        let mut channel = Channel::without_carrier(blocks_per_second);
        for _ in 0..2 {
            let louder = channel.hear(30, noise(QUIET_DB + LOUDER_DB));
            channel.assert_open_for(WITHOUT_CARRIER_SECONDS, &louder);
            channel.assert_floor(QUIET_DB + LOUDER_DB);
            assert!(all(&channel.hear(5, noise(QUIET_DB)), false));
        }
    }
}

/// Speech without a carrier is as uneven as noise.
#[test]
fn without_a_carrier_to_expect_a_transmission_of_eight_seconds_is_heard_in_full() {
    for blocks_per_second in BLOCK_RATES {
        let mut channel = Channel::without_carrier(blocks_per_second);
        for _ in 0..3 {
            assert!(all(&channel.hear(8, noise(QUIET_DB + CALL_DB)), true));
            assert!(all(&channel.hear(2, noise(QUIET_DB)), false));
        }
    }
}

#[test]
fn time_heard_before_the_mode_changed_does_not_count_after_it() {
    let mut channel = Channel::quiet(USUAL);
    let louder = noise(QUIET_DB + LOUDER_DB);
    let carrier = channel.blocks(60);
    channel.hear_signal(carrier, QUIET_DB, fm(LOUDER_DB));
    channel.hear(2, louder);
    channel.gate.set_carrier_expected(false);
    assert!(all(&channel.hear(9, louder), true));
    channel.gate.set_carrier_expected(true);
    let after = channel.hear(10, louder);
    channel.assert_open_for_static_seconds(&after);
}

/// Static that a call on top of it ends has its level taken for the quiet
/// one. The 120 seconds of a stuck gate start with that.
#[test]
fn a_call_that_follows_static_is_heard_for_two_minutes() {
    const STATIC_DB: f32 = 12.0;
    let mut channel = Channel::quiet(USUAL);
    let blocks = channel.blocks(3);
    assert!(all(
        &channel.hear_blocks(blocks, noise(QUIET_DB + STATIC_DB)),
        true
    ));
    let call = call(STATIC_DB + CALL_DB);
    assert!(all(&channel.hear(STUCK_SECONDS - 1, call), true));
    channel.assert_floor(QUIET_DB + STATIC_DB);
    channel.hear(2, call);
    assert!(!channel.gate.is_open());
}

/// A block without a level closes the gate without a look at it. What was
/// heard until then must not count for what opens the gate again.
#[test]
fn a_gate_closed_by_a_block_without_a_level_forgets_the_time_it_was_open() {
    let not_finite = [Complex::new(f32::NAN, 0.0)];
    for broken in [&not_finite[..], &[]] {
        let mut channel = Channel::without_carrier(USUAL);
        let louder = noise(QUIET_DB + LOUDER_DB);
        // The next block would end the stretch.
        assert!(all(&channel.hear(10, louder), true));
        channel
            .gate
            .process(broken, &mut not_finite.clone())
            .unwrap();
        assert!(!channel.gate.is_open());
        assert!(all(&channel.hear_blocks(1, louder), true));
        channel.assert_floor(QUIET_DB);
    }
}

/// Three seconds are over in the middle of a window here. Nobody has looked
/// yet whether the blocks of its first half have a carrier.
#[test]
fn a_carrier_that_starts_just_before_the_three_seconds_are_over_is_not_static() {
    const BLOCKS_PER_WINDOW: usize = 6;
    const BLOCK_LEN: usize = 7 * RATE_HZ / 1_000;
    const WINDOWS_OF_STATIC: usize = 71;
    let rate = SampleRate::new(RATE_HZ as f64).unwrap();
    for (call_follows, found) in [(false, true), (true, false)] {
        let mut stretch = StaticStretch::new();
        let mut source = Background::new();
        let mut block = [Complex::default(); BLOCK_LEN];
        let mut levels = Vec::new();
        for n in 0..(WINDOWS_OF_STATIC + 1) * BLOCKS_PER_WINDOW {
            source.fill(&mut block, QUIET_DB);
            if call_follows && n >= WINDOWS_OF_STATIC * BLOCKS_PER_WINDOW {
                for (i, sample) in block.iter_mut().enumerate() {
                    *sample += fm(LOUDER_DB)(time(n * BLOCK_LEN + i));
                }
            }
            stretch.observe(&block, QUIET_DB, rate.duration_of(BLOCK_LEN));
            levels.extend(stretch.take_typical_db());
        }
        assert_eq!(!levels.is_empty(), found, "a call follows: {call_follows}");
    }
}

// --- Blocks of unusual length ---

/// Not through the gate: single samples of noise are so uneven that they
/// close it again and again.
#[test]
fn static_in_blocks_of_one_sample_is_static_and_a_call_is_not() {
    let rate = SampleRate::new(RATE_HZ as f64).unwrap();
    for (has_call, blocks) in [(false, 3 * RATE_HZ), (true, 10 * RATE_HZ)] {
        let mut stretch = StaticStretch::new();
        let mut source = Background::new();
        let mut found_at = None;
        for n in 0..=blocks {
            let mut sample = [Complex::default()];
            source.fill(&mut sample, QUIET_DB);
            if has_call {
                sample[0] += fm(LOUDER_DB)(time(n));
            }
            let level_db = 20.0 * sample[0].amplitude().max(f32::MIN_POSITIVE).log10();
            stretch.observe(&sample, level_db, rate.duration_of(1));
            if let Some(typical_db) = stretch.take_typical_db() {
                assert!((typical_db - QUIET_DB).abs() < TOLERANCE_DB);
                found_at = found_at.or(Some(n as f64 / RATE_HZ as f64));
            }
        }
        assert_eq!(found_at.is_some(), !has_call);
        assert!(found_at.is_none_or(|at| (at - STATIC_SECONDS).abs() < 0.01));
    }
}

#[test]
fn blocks_of_one_sample_and_of_several_seconds_keep_a_call() {
    const LONG_BLOCK_SECONDS: usize = 4;
    // Settled in usual blocks, as settling counts them.
    let mut channel = Channel::quiet(USUAL);
    channel.block_len = 1;
    let call_blocks = channel.blocks(5);
    assert!(all(
        &channel.hear_signal(call_blocks, QUIET_DB, fm(LOUDER_DB)),
        true
    ));

    let mut channel = Channel::quiet(USUAL);
    channel.block_len = LONG_BLOCK_SECONDS * RATE_HZ;
    assert!(all(&channel.hear_signal(5, QUIET_DB, fm(LOUDER_DB)), true));
    channel.hear_blocks(1, noise(QUIET_DB));
    let louder = channel.hear_blocks(3, noise(QUIET_DB + LOUDER_DB));
    assert_eq!(louder, [true, false, false]);
}
