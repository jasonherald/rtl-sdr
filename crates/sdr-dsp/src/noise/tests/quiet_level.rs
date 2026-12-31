//! What auto-squelch learns of the background, and when it learns it (#1246).
use super::calibration::Background;
use super::*;

pub(super) const RATE_HZ: usize = 24_000;
/// Blocks per second of a slow receiver, of a usual one and of a fast one.
pub(super) const BLOCK_RATES: [usize; 3] = [10, 50, 500];
pub(super) const USUAL: usize = BLOCK_RATES[1];
pub(super) const QUIET_DB: f32 = -60.0;
/// Long enough to settle at every block rate, and to learn after that.
const START_SECONDS: usize = 10;
/// The window over which the quiet level is the lowest one.
const WINDOW_SECONDS: usize = 60;
pub(super) const STUCK_SECONDS: usize = 120;
/// How close the quiet level comes to the true one.
pub(super) const TOLERANCE_DB: f32 = 1.0;
/// Opens the gate with room to spare.
pub(super) const CALL_DB: f32 = 20.0;

/// A carrier in the background noise, at an amplitude so far above it.
#[derive(Clone, Copy)]
pub(super) struct Air {
    noise_db: f32,
    carrier_db: Option<f32>,
}

pub(super) fn noise(noise_db: f32) -> Air {
    Air {
        noise_db,
        carrier_db: None,
    }
}

pub(super) fn call(above_db: f32) -> Air {
    Air {
        noise_db: QUIET_DB,
        carrier_db: Some(QUIET_DB + above_db),
    }
}

/// The time of a sample in seconds. It starts again every two seconds, so
/// that `f32` has enough digits for a phase.
pub(super) fn time(sample: usize) -> f32 {
    let sample = u16::try_from(sample % (2 * RATE_HZ)).unwrap();
    f32::from(sample) / f32::from(u16::try_from(RATE_HZ).unwrap())
}

/// A receiver on one channel, in a mode whose signals have a carrier. The signal does not depend on the block rate.
pub(super) struct Channel {
    pub(super) gate: PowerSquelch,
    source: Background,
    pub(super) block_len: usize,
    /// Samples heard so far.
    samples: usize,
}

impl Channel {
    pub(super) fn new(blocks_per_second: usize) -> Self {
        let rate = SampleRate::new(RATE_HZ as f64).unwrap();
        let mut gate = PowerSquelch::new(-100.0, rate);
        gate.set_auto_squelch(true);
        gate.set_carrier_expected(true);
        Self {
            gate,
            source: Background::new(),
            block_len: RATE_HZ / blocks_per_second,
            samples: 0,
        }
    }

    /// One that has heard nothing but the background so far.
    pub(super) fn quiet(blocks_per_second: usize) -> Self {
        let mut channel = Self::new(blocks_per_second);
        channel.hear(START_SECONDS, noise(QUIET_DB));
        assert!(!channel.gate.is_open());
        channel.assert_floor(QUIET_DB);
        channel
    }

    /// One whose next block is the first that the gate decides on.
    pub(super) fn settling_ended(blocks_per_second: usize) -> Self {
        let mut channel = Self::new(blocks_per_second);
        channel.hear_blocks(NOISE_FLOOR_SETTLE_BLOCKS as usize, noise(QUIET_DB));
        assert!(!channel.gate.is_ready() && channel.gate.is_open());
        channel.assert_floor(QUIET_DB);
        channel
    }

    /// The state of the gate after each block.
    pub(super) fn hear(&mut self, seconds: usize, air: Air) -> Vec<bool> {
        self.hear_blocks(seconds * RATE_HZ / self.block_len, air)
    }

    pub(super) fn hear_blocks(&mut self, blocks: usize, air: Air) -> Vec<bool> {
        let carrier = air.carrier_db.map_or(0.0, |db| 10_f32.powf(db / 20.0));
        self.hear_signal(blocks, air.noise_db, |_| Complex::new(carrier, 0.0))
    }

    /// A signal by its [`time`], in noise.
    pub(super) fn hear_signal(
        &mut self,
        blocks: usize,
        noise_db: f32,
        mut signal: impl FnMut(f32) -> Complex,
    ) -> Vec<bool> {
        let mut input = vec![Complex::default(); self.block_len];
        let mut output = input.clone();
        let mut gate = Vec::with_capacity(blocks);
        for _ in 0..blocks {
            self.source.fill(&mut input, noise_db);
            for sample in &mut input {
                *sample += signal(time(self.samples));
                self.samples += 1;
            }
            self.gate.process(&input, &mut output).unwrap();
            gate.push(self.gate.is_open());
        }
        gate
    }

    pub(super) fn floor(&self) -> f32 {
        self.gate.noise_floor_db()
    }

    #[track_caller]
    pub(super) fn assert_floor(&self, db: f32) {
        let floor = self.floor();
        assert!((floor - db).abs() < TOLERANCE_DB, "{floor} dB, not {db} dB");
    }
}

pub(super) fn all(gate: &[bool], open: bool) -> bool {
    gate.iter().all(|&is| is == open)
}

// --- The gate ---

#[test]
fn a_transmission_of_a_minute_keeps_the_gate_open() {
    const MINUTE: usize = 60;
    for above_db in [15.0, 40.0] {
        for blocks_per_second in BLOCK_RATES {
            let mut channel = Channel::quiet(blocks_per_second);
            let during = channel.hear(MINUTE, call(above_db));
            let open = during.iter().filter(|&&is| is).count();
            assert_eq!(
                open,
                during.len(),
                "{above_db} dB at {blocks_per_second} blocks/s"
            );
            assert!(all(&channel.hear(MINUTE, noise(QUIET_DB)), false));
        }
    }
}

#[test]
fn a_carrier_that_never_goes_away_does_not_hold_the_gate_open_for_ever() {
    for blocks_per_second in BLOCK_RATES {
        let mut channel = Channel::quiet(blocks_per_second);
        assert!(all(&channel.hear(STUCK_SECONDS, call(CALL_DB)), true));
        // It stays closed on the same carrier.
        assert!(all(&channel.hear(5, call(CALL_DB)), false));
        channel.assert_floor(QUIET_DB + CALL_DB);
        // It ends at last, and the next call is heard again.
        assert!(all(&channel.hear(2, noise(QUIET_DB)), false));
        channel.assert_floor(QUIET_DB);
        assert!(all(&channel.hear(1, call(CALL_DB)), true));
    }
}

#[test]
fn a_signal_well_above_a_carrier_that_closed_the_gate_opens_it() {
    const LOUDER_DB: f32 = 15.0;
    let mut channel = Channel::quiet(USUAL);
    channel.hear(STUCK_SECONDS + 1, call(CALL_DB));
    assert!(!channel.gate.is_open());
    assert!(all(&channel.hear(1, call(CALL_DB + LOUDER_DB)), true));
}

/// Inside the hysteresis a gate that was open would stay open.
#[test]
fn after_a_stuck_stretch_only_the_open_margin_keeps_the_gate_open() {
    const BETWEEN_THE_MARGINS_DB: f32 = 8.0;
    let mut channel = Channel::quiet(USUAL);
    channel.hear(STUCK_SECONDS, call(CALL_DB));
    assert!(channel.gate.is_open());
    channel.hear_blocks(1, call(CALL_DB + BETWEEN_THE_MARGINS_DB));
    assert!(!channel.gate.is_open());
}

/// The time counts without a break only.
#[test]
fn two_calls_do_not_add_up_to_a_stuck_gate() {
    let mut channel = Channel::quiet(USUAL);
    channel.hear(STUCK_SECONDS - 10, call(CALL_DB));
    channel.hear_blocks(1, noise(QUIET_DB));
    assert!(!channel.gate.is_open());
    assert!(all(&channel.hear(STUCK_SECONDS - 10, call(CALL_DB)), true));
}

#[test]
fn a_start_on_a_live_signal_opens_the_gate_and_closes_it_when_the_signal_ends() {
    for blocks_per_second in BLOCK_RATES {
        let mut channel = Channel::new(blocks_per_second);
        assert!(all(&channel.hear(2 * START_SECONDS, call(CALL_DB)), true));
        assert!(channel.gate.is_ready());
        assert!(all(&channel.hear(5, noise(QUIET_DB)), false));
        channel.assert_floor(QUIET_DB);
    }
}

#[test]
fn the_same_signal_gives_the_same_result_at_any_block_rate() {
    const SAME_LEVEL_DB: f32 = 0.5;
    const LOWER_DB: f32 = -68.0;
    const WEAK_DB: f32 = -64.0;
    let script = [
        (START_SECONDS, noise(QUIET_DB)),
        (20, call(CALL_DB)),
        (5, noise(QUIET_DB)),
        (5, noise(LOWER_DB)),
        (10, noise(WEAK_DB)),
        (3, call(CALL_DB)),
        (WINDOW_SECONDS + 5, noise(WEAK_DB)),
        (STUCK_SECONDS + 5, call(CALL_DB)),
        (5, noise(QUIET_DB)),
    ];
    let play = |blocks_per_second| {
        let mut channel = Channel::new(blocks_per_second);
        let mut floors = Vec::new();
        let mut gate = Vec::new();
        for (seconds, air) in script {
            gate.extend(channel.hear(seconds, air));
            floors.push(channel.floor());
        }
        // The number of blocks to settle is the same at every rate.
        let ready = START_SECONDS * blocks_per_second - 1;
        let changes: Vec<f64> = (ready..gate.len() - 1)
            .filter(|&block| gate[block] != gate[block + 1])
            .map(|block| (block + 1) as f64 / blocks_per_second as f64)
            .collect();
        (floors, changes)
    };
    let (slow_floors, slow_changes) = play(BLOCK_RATES[0]);
    assert_eq!(slow_changes.len(), 6, "{slow_changes:?}");
    let slow_block = 1.0 / BLOCK_RATES[0] as f64;
    for blocks_per_second in [BLOCK_RATES[1], BLOCK_RATES[2]] {
        let (floors, changes) = play(blocks_per_second);
        for (floor, slow) in floors.iter().zip(&slow_floors) {
            assert!(
                (floor - slow).abs() < SAME_LEVEL_DB,
                "{floors:?} at {blocks_per_second}, {slow_floors:?}"
            );
        }
        assert_eq!(changes.len(), slow_changes.len(), "{changes:?}");
        for (at, slow) in changes.iter().zip(&slow_changes) {
            assert!(
                (at - slow).abs() <= slow_block + f64::EPSILON * 1e3,
                "{changes:?} at {blocks_per_second}, {slow_changes:?}"
            );
        }
    }
}

// --- What enters the quiet level ---

#[test]
fn a_reading_taken_with_the_gate_open_does_not_enter_the_quiet_level() {
    let mut channel = Channel::quiet(USUAL);
    let before = channel.floor();
    for _ in 0..WINDOW_SECONDS {
        channel.hear(1, call(CALL_DB));
        assert!(channel.gate.is_open());
        assert_eq!(channel.floor().to_bits(), before.to_bits());
    }
}

/// Nor do the first and the last block of a call, whose level is between
/// the two: a channel of short calls would take them for its background.
#[test]
fn the_blocks_that_open_and_close_the_gate_do_not_enter_either() {
    const ALMOST_CLOSED_DB: f32 = 5.0;
    let mut channel = Channel::quiet(USUAL);
    let before = channel.floor();
    for _ in 0..2 * WINDOW_SECONDS * USUAL {
        channel.hear_blocks(1, call(CALL_DB));
        channel.hear_blocks(1, noise(QUIET_DB + ALMOST_CLOSED_DB));
        assert!(!channel.gate.is_open());
    }
    assert_eq!(channel.floor().to_bits(), before.to_bits());
}

/// As loud as a block can be without opening the gate.
const CLICK_DB: f32 = 9.0;

#[test]
fn a_dropout_or_a_click_does_not_move_the_quiet_level() {
    const SILENCE_DB: f32 = -200.0;
    for (blocks_per_second, dropout_blocks) in [(10, 3), (50, 10), (500, 100)] {
        let mut channel = Channel::quiet(blocks_per_second);
        for (blocks, air) in [
            (dropout_blocks, noise(SILENCE_DB)),
            (1, noise(QUIET_DB + CLICK_DB)),
            (1, call(CALL_DB)),
        ] {
            channel.hear_blocks(blocks, air);
            for _ in 0..3 * blocks_per_second {
                channel.hear_blocks(1, noise(QUIET_DB));
                channel.assert_floor(QUIET_DB);
                assert!(!channel.gate.is_open());
            }
        }
    }
}

/// Later on, the intervals without the click would hide it.
#[test]
fn a_click_in_the_first_interval_does_not_move_the_quiet_level() {
    for blocks_per_second in BLOCK_RATES {
        let mut channel = Channel::new(blocks_per_second);
        channel.hear_blocks(NOISE_FLOOR_SETTLE_BLOCKS as usize, noise(QUIET_DB));
        channel.hear_blocks(blocks_per_second / 2, noise(QUIET_DB));
        channel.hear_blocks(1, noise(QUIET_DB + CLICK_DB));
        assert!(!channel.gate.is_open());
        channel.hear(1, noise(QUIET_DB));
        channel.assert_floor(QUIET_DB);
    }
}

#[test]
fn the_quiet_level_follows_a_fall_of_the_background_within_two_seconds() {
    const LOWER_DB: f32 = -75.0;
    for blocks_per_second in BLOCK_RATES {
        // At every phase of the intervals.
        for tenths in 0..10 {
            let mut channel = Channel::quiet(blocks_per_second);
            channel.hear_blocks(tenths * blocks_per_second / 10, noise(QUIET_DB));
            channel.hear(2, noise(LOWER_DB));
            channel.assert_floor(LOWER_DB);
        }
    }
}

/// Below the open margin.
pub(super) const WEAK_DB: f32 = 7.0;

#[test]
fn a_weak_signal_of_twenty_seconds_does_not_raise_the_quiet_level() {
    let mut channel = Channel::quiet(USUAL);
    assert!(all(&channel.hear(20, noise(QUIET_DB + WEAK_DB)), false));
    channel.assert_floor(QUIET_DB);
}

#[test]
fn a_background_that_stays_higher_for_the_whole_window_raises_the_quiet_level() {
    let mut channel = Channel::quiet(USUAL);
    channel.hear(WINDOW_SECONDS - 2, noise(QUIET_DB + WEAK_DB));
    channel.assert_floor(QUIET_DB);
    channel.hear(4, noise(QUIET_DB + WEAK_DB));
    channel.assert_floor(QUIET_DB + WEAK_DB);
}

/// What settling ends with is a guess. The first interval of the tracker's
/// own readings replaces it, also when they are higher.
#[test]
fn the_first_interval_replaces_the_level_that_settling_ended_with() {
    // Below the close margin: settling leaves the gate open.
    const ERROR_DB: f32 = 5.0;
    for blocks_per_second in BLOCK_RATES {
        let mut channel = Channel::settling_ended(blocks_per_second);
        let seed = channel.floor();
        // One interval is a second.
        channel.hear_blocks(blocks_per_second * 9 / 10, noise(QUIET_DB + ERROR_DB));
        // The first of these closed the gate that settling held open.
        assert_eq!(channel.floor().to_bits(), seed.to_bits());
        channel.hear_blocks(blocks_per_second * 3 / 10, noise(QUIET_DB + ERROR_DB));
        channel.assert_floor(QUIET_DB + ERROR_DB);
    }
}

/// A read can be longer than an interval.
#[test]
fn a_block_of_several_seconds_counts_for_all_of_them() {
    const SECONDS_PER_BLOCK: usize = 3;
    let mut channel = Channel::quiet(USUAL);
    channel.block_len = SECONDS_PER_BLOCK * RATE_HZ;
    let blocks = WINDOW_SECONDS / SECONDS_PER_BLOCK;
    channel.hear_blocks(blocks - 1, noise(QUIET_DB + WEAK_DB));
    channel.assert_floor(QUIET_DB);
    channel.hear_blocks(2, noise(QUIET_DB + WEAK_DB));
    channel.assert_floor(QUIET_DB + WEAK_DB);
}

// --- What starts it again ---

#[test]
fn an_invalid_sample_rate_is_refused() {
    for hz in [0.0, -48_000.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(
            matches!(SampleRate::new(hz), Err(DspError::InvalidParameter(_))),
            "{hz}"
        );
    }
    assert!(SampleRate::new(RATE_HZ as f64).is_ok());
}

#[test]
fn a_change_of_the_sample_rate_starts_the_tracker_again() {
    for (factor, floor) in [(1, QUIET_DB), (2, QUIET_DB + WEAK_DB)] {
        let mut channel = Channel::quiet(USUAL);
        let rate = SampleRate::new((RATE_HZ * factor) as f64).unwrap();
        channel.gate.set_sample_rate(rate);
        assert!(channel.gate.is_ready(), "no need to settle again");
        // What it knew is where it starts.
        channel.assert_floor(QUIET_DB);
        channel.hear(2 * factor, noise(QUIET_DB + WEAK_DB));
        channel.assert_floor(floor);
    }
}

#[test]
fn a_rearm_forgets_the_quiet_level_and_the_time_the_gate_was_open() {
    let mut channel = Channel::quiet(USUAL);
    channel.hear(STUCK_SECONDS - 10, call(CALL_DB));
    channel.gate.rearm_auto_squelch();
    assert!(channel.floor() < QUIET_DB - CALL_DB);
    assert!(all(&channel.hear(STUCK_SECONDS - 10, call(CALL_DB)), true));
    channel.gate.rearm_auto_squelch();
    channel.hear(3, noise(QUIET_DB + WEAK_DB));
    channel.assert_floor(QUIET_DB + WEAK_DB);
}
