//! Auto-squelch on a channel that a scan comes back to (#1246).
use super::quiet_level::*;
use super::*;
use std::time::Duration;

/// What a scanner allows for samples of the channel before.
const STALE_MS: usize = 30;
const STALE: Duration = Duration::from_millis(STALE_MS as u64);
/// What the scanner gives a channel where it hears nothing.
const VISIT_MS: usize = STALE_MS + 100;
const QUIETER_DB: f32 = -75.0;
/// Hardly above the margin that opens the gate.
const WEAK_CALL_DB: f32 = 12.0;

impl Channel {
    fn land(&mut self, known: Option<&ChannelLevel>) {
        self.gate.begin_visit(known, STALE);
    }

    fn hear_ms(&mut self, ms: usize, air: Air) -> Vec<bool> {
        self.hear_blocks((ms * RATE_HZ / 1000).div_ceil(self.block_len), air)
    }

    /// One visit to a channel that is `known`, and what is known after it.
    fn visit(&mut self, known: &ChannelLevel, ms: usize, air: Air) -> ChannelLevel {
        self.land(Some(known));
        self.hear_ms(ms, air);
        self.gate.end_visit().unwrap()
    }
}

/// A channel that was heard at `db` for some time.
fn known(blocks_per_second: usize, db: f32) -> ChannelLevel {
    let mut channel = Channel::new(blocks_per_second);
    channel.land(None);
    channel.hear(10, noise(db));
    let level = channel.gate.end_visit().unwrap();
    assert!((level.level_db() - db).abs() < TOLERANCE_DB);
    level
}

#[track_caller]
fn assert_level(level: &ChannelLevel, db: f32) {
    let is = level.level_db();
    assert!((is - db).abs() < TOLERANCE_DB, "{is} dB, not {db} dB");
}

// --- The gate on landing ---

#[test]
fn a_known_level_decides_on_the_first_block() {
    for blocks_per_second in BLOCK_RATES {
        let level = known(blocks_per_second, QUIET_DB);
        let mut channel = Channel::new(blocks_per_second);
        for (air, open) in [
            (noise(QUIET_DB), false),
            (call(WEAK_CALL_DB), true),
            (call(CALL_DB), true),
        ] {
            channel.land(Some(&level));
            assert!(channel.gate.is_ready());
            assert!(all(&channel.hear_ms(1000, air), open));
        }
    }
}

/// The call is so weak that settling takes it for the background, and mutes
/// it to its end.
#[test]
fn a_weak_call_in_progress_on_landing_is_heard_to_its_end() {
    const CALL_IN_PROGRESS_DB: f32 = -60.0;
    const SECONDS: usize = 20;
    let amplitude = 10_f32.powf(CALL_IN_PROGRESS_DB / 20.0);
    for blocks_per_second in BLOCK_RATES {
        let level = known(blocks_per_second, QUIETER_DB);
        let mut channel = Channel::new(blocks_per_second);
        let mut land = |known| {
            channel.land(known);
            let blocks = SECONDS * blocks_per_second;
            channel.hear_signal(blocks, QUIETER_DB, |_| Complex::new(amplitude, 0.0))
        };
        assert!(all(&land(Some(&level)), true));
        let settled = land(None);
        assert!(all(&settled[NOISE_FLOOR_SETTLE_BLOCKS as usize..], false));
    }
}

/// The gate was open on the channel before. Its hysteresis is not for this one.
#[test]
fn landing_closes_the_gate_of_the_channel_before() {
    const BETWEEN_THE_MARGINS_DB: f32 = 8.0;
    let level = known(USUAL, QUIET_DB);
    let mut channel = Channel::quiet(USUAL);
    channel.hear(1, call(CALL_DB));
    assert!(channel.gate.is_open());
    channel.land(Some(&level));
    channel.hear_blocks(1, noise(QUIET_DB + BETWEEN_THE_MARGINS_DB));
    assert!(!channel.gate.is_open());
}

#[test]
fn without_a_known_level_a_visit_settles() {
    let mut channel = Channel::quiet(USUAL);
    channel.land(None);
    let settling = NOISE_FLOOR_SETTLE_BLOCKS as usize;
    assert!(all(&channel.hear_blocks(settling, noise(QUIET_DB)), true));
    assert!(!channel.gate.is_ready());
    channel.hear_blocks(1, noise(QUIET_DB));
    assert!(channel.gate.is_ready() && !channel.gate.is_open());
    // That is enough for the next visit.
    assert_level(&channel.gate.end_visit().unwrap(), QUIET_DB);
    channel.land(None);
    channel.hear_blocks(settling, noise(QUIET_DB));
    assert!(channel.gate.end_visit().is_none());
}

#[test]
fn a_manual_squelch_ignores_visits() {
    let level = known(USUAL, QUIET_DB);
    let mut gate = power_squelch(-50.0);
    let input = [Complex::new(0.1, 0.0); 480];
    let mut output = input;
    gate.process(&input, &mut output).unwrap();
    gate.begin_visit(Some(&level), STALE);
    assert!(gate.is_open() && gate.end_visit().is_none());
    // Nor is one left over when auto-squelch is switched off.
    gate.set_auto_squelch(true);
    gate.begin_visit(Some(&level), STALE);
    gate.set_auto_squelch(false);
    assert!(gate.end_visit().is_none());
}

#[test]
fn a_rearm_ends_the_visit() {
    let level = known(USUAL, QUIET_DB);
    let mut channel = Channel::new(USUAL);
    channel.land(Some(&level));
    channel.hear(1, noise(QUIET_DB));
    channel.gate.rearm_auto_squelch();
    channel.hear(5, noise(QUIET_DB));
    assert!(channel.gate.end_visit().is_none());
}

// --- What a visit teaches ---

#[test]
fn a_reading_taken_with_the_gate_open_does_not_enter_the_channel_level() {
    let level = known(USUAL, QUIET_DB);
    let mut channel = Channel::new(USUAL);
    channel.land(Some(&level));
    assert!(all(&channel.hear(60, call(CALL_DB)), true));
    let after = channel.gate.end_visit().unwrap();
    assert_eq!(after.level_db().to_bits(), level.level_db().to_bits());
    assert!(!after.background_rose());
}

/// The block that closes the gate is half call, half background. On a busy
/// channel there can be more of those than of quiet ones.
#[test]
fn a_block_that_closes_the_gate_does_not_enter_the_channel_level() {
    const BLOCKS_PER_SECOND: usize = 10;
    const CLOSING_DB: f32 = 5.0;
    let mut channel = Channel::new(BLOCKS_PER_SECOND);
    let mut after = known(BLOCKS_PER_SECOND, QUIET_DB);
    for _ in 0..70 * BLOCKS_PER_SECOND {
        channel.land(Some(&after));
        assert!(channel.hear_blocks(1, call(CALL_DB))[0]);
        assert!(!channel.hear_blocks(1, noise(QUIET_DB + CLOSING_DB))[0]);
        after = channel.gate.end_visit().unwrap();
    }
    assert_level(&after, QUIET_DB);
}

/// A loud channel before a quiet one, and the other way round. Without the
/// wait, the level would follow the one before.
#[test]
fn stale_samples_after_a_hop_do_not_enter_the_channel_level() {
    for blocks_per_second in BLOCK_RATES {
        for before_db in [QUIETER_DB, QUIET_DB + 7.0] {
            let mut channel = Channel::new(blocks_per_second);
            let mut after = known(blocks_per_second, QUIET_DB);
            for _ in 0..1000 {
                channel.land(Some(&after));
                channel.hear_ms(STALE_MS, noise(before_db));
                after = channel.gate.end_visit().unwrap();
            }
            assert_level(&after, QUIET_DB);
        }
    }
}

/// Each visit has a tenth of a second for it.
#[test]
fn the_quiet_time_of_short_visits_adds_up() {
    const RISE_DB: f32 = 7.0;
    let mut channel = Channel::new(USUAL);
    let mut after = known(USUAL, QUIET_DB);
    // Ten seconds of it are in the level already.
    for _ in 0..40 * 10 {
        after = channel.visit(&after, VISIT_MS, noise(QUIET_DB + RISE_DB));
    }
    assert_level(&after, QUIET_DB);
    for _ in 0..25 * 10 {
        after = channel.visit(&after, VISIT_MS, noise(QUIET_DB + RISE_DB));
    }
    assert_level(&after, QUIET_DB + RISE_DB);
}

/// Whatever the visits before left unfinished.
#[test]
fn a_fall_is_learned_on_the_second_visit() {
    for blocks_per_second in [100, 153, 611] {
        for before_ms in (0..400).step_by(10) {
            let mut channel = Channel::new(blocks_per_second);
            channel.land(Some(&known(blocks_per_second, QUIET_DB)));
            channel.hear_ms(STALE_MS + before_ms, noise(QUIET_DB));
            let mut after = channel.gate.end_visit().unwrap();
            for _ in 0..2 {
                after = channel.visit(&after, VISIT_MS, noise(QUIETER_DB));
            }
            assert_level(&after, QUIETER_DB);
        }
    }
}

/// A weak call can be in it.
#[test]
fn a_rise_is_not_learned_from_a_few_visits() {
    let mut channel = Channel::new(USUAL);
    let mut after = known(USUAL, QUIET_DB);
    for _ in 0..20 {
        after = channel.visit(&after, VISIT_MS, noise(QUIET_DB + WEAK_DB));
    }
    assert_level(&after, QUIET_DB);
}

/// Up to 80 ms of silence in 200 ms are hidden by the median. Samples that
/// were made up for lost ones do not count, however many there are.
#[test]
fn a_gap_does_not_lower_the_level() {
    const MADE_UP_DB: f32 = -200.0;
    for (ms, db) in [(80, QUIETER_DB), (10_000, MADE_UP_DB)] {
        let mut channel = Channel::new(USUAL);
        channel.land(Some(&known(USUAL, QUIET_DB)));
        channel.hear_ms(STALE_MS + 200, noise(QUIET_DB));
        channel.hear_ms(ms, noise(db));
        channel.hear(2, noise(QUIET_DB));
        assert_level(&channel.gate.end_visit().unwrap(), QUIET_DB);
    }
    // Nor is a channel settled on them.
    let mut channel = Channel::new(USUAL);
    channel.land(None);
    channel.hear(2, noise(MADE_UP_DB));
    assert!(channel.gate.end_visit().is_none());
}

/// The gate goes on, but a fall takes a second again.
#[test]
fn the_rules_for_a_visit_end_with_it() {
    let mut channel = Channel::new(USUAL);
    channel.land(Some(&known(USUAL, QUIET_DB)));
    assert!(channel.gate.end_visit().is_some());
    assert!(channel.gate.is_ready());
    assert!(channel.gate.end_visit().is_none());
    channel.hear_ms(400, noise(QUIETER_DB));
    channel.assert_floor(QUIET_DB);
}

// --- A wrong level heals ---

/// So loud that the gate opens on the background itself. What was heard of
/// the channel before that does not bring the old level back.
#[test]
fn a_level_that_is_too_low_is_corrected_while_the_gate_is_open() {
    const STATIC_SECONDS: usize = 3;
    for blocks_per_second in BLOCK_RATES {
        for before_ms in [0, 100, 200] {
            let mut channel = Channel::new(blocks_per_second);
            channel.land(Some(&known(blocks_per_second, QUIETER_DB)));
            channel.hear_ms(STALE_MS + before_ms, noise(QUIETER_DB));
            let gate = channel.hear(STATIC_SECONDS + 1, noise(QUIET_DB));
            assert!(gate[1]);
            assert!(!channel.gate.is_open());
            let after = channel.gate.end_visit().unwrap();
            assert!(after.background_rose());
            assert_level(&after, QUIET_DB);
            channel.land(Some(&after));
            assert!(all(&channel.hear(5, noise(QUIET_DB)), false));
            // It did not get louder again.
            assert!(!channel.gate.end_visit().unwrap().background_rose());
        }
    }
}

/// A mode without a carrier has no test for static.
#[test]
fn a_gate_stuck_on_something_without_a_carrier_says_that_the_background_rose() {
    for (carrier, seconds) in [
        (true, STUCK_SECONDS),
        (
            false,
            super::super::quiet_level::STUCK_OPEN_SECONDS_WITHOUT_CARRIER,
        ),
    ] {
        let mut channel = Channel::new(USUAL);
        channel.gate.set_carrier_expected(carrier);
        channel.land(Some(&known(USUAL, QUIET_DB)));
        channel.hear(seconds + 1, call(CALL_DB));
        assert!(!channel.gate.is_open());
        let after = channel.gate.end_visit().unwrap();
        assert_eq!(after.background_rose(), !carrier);
    }
}

#[test]
fn a_carrier_that_never_goes_away_holds_one_visit_only_and_then_heals() {
    let level = known(USUAL, QUIET_DB);
    let mut channel = Channel::new(USUAL);
    channel.land(Some(&level));
    assert!(all(&channel.hear(STUCK_SECONDS, call(CALL_DB)), true));
    channel.hear_blocks(1, call(CALL_DB));
    assert!(!channel.gate.is_open());
    let learned = channel.gate.end_visit().unwrap();
    assert_level(&learned, QUIET_DB + CALL_DB);
    channel.land(Some(&learned));
    assert!(all(&channel.hear(5, call(CALL_DB)), false));
    // The carrier has ended.
    let mut after = learned;
    for _ in 0..2 {
        after = channel.visit(&after, VISIT_MS, noise(QUIET_DB));
    }
    assert_level(&after, QUIET_DB);
    channel.land(Some(&after));
    assert!(all(&channel.hear(1, call(WEAK_CALL_DB)), true));
}

/// It is there before the channel was ever quiet, so the gate settles on a
/// part of it.
#[test]
fn a_level_that_settled_low_says_so_once_it_is_corrected() {
    const SETTLED_BLOCKS: usize = NOISE_FLOOR_SETTLE_BLOCKS as usize + 1;
    let mut channel = Channel::new(USUAL);
    channel.land(None);
    channel.hear_blocks(SETTLED_BLOCKS, noise(QUIET_DB));
    let corrected = |channel: &mut Channel, seconds| {
        assert!(all(&channel.hear(seconds, call(CALL_DB)), true));
        let level = channel.gate.end_visit().unwrap();
        channel.land(Some(&level));
        level.was_corrected()
    };
    // However long a call is, up to where it is taken for stuck.
    assert!(!corrected(&mut channel, STUCK_SECONDS));
    channel.hear(STUCK_SECONDS, call(CALL_DB));
    channel.hear_blocks(1, call(CALL_DB));
    let level = channel.gate.end_visit().unwrap();
    assert!(level.was_corrected() && !level.background_rose());
    assert_level(&level, QUIET_DB + CALL_DB);
    // Of one visit only.
    channel.land(Some(&level));
    channel.hear(1, call(CALL_DB));
    assert!(!channel.gate.end_visit().unwrap().was_corrected());
}

#[test]
fn visits_give_the_same_result_at_any_block_rate() {
    const SAME_LEVEL_DB: f32 = 0.5;
    // Whole blocks at every rate.
    let script = [
        (400, noise(QUIET_DB)),
        (500, noise(QUIET_DB - 5.0)),
        (600, call(CALL_DB)),
        (200, noise(QUIET_DB)),
        (5000, noise(QUIET_DB + 10.0)),
        (500, noise(QUIETER_DB)),
        (4000, noise(QUIET_DB)),
    ];
    let play = |blocks_per_second| {
        let mut channel = Channel::new(blocks_per_second);
        let mut level = known(blocks_per_second, QUIET_DB + 4.0);
        script.map(|(ms, air)| {
            level = channel.visit(&level, ms, air);
            (level.level_db(), channel.gate.is_open())
        })
    };
    let usual = play(USUAL);
    for blocks_per_second in BLOCK_RATES {
        let other = play(blocks_per_second);
        for (a, b) in usual.iter().zip(&other) {
            assert!(
                (a.0 - b.0).abs() < SAME_LEVEL_DB && a.1 == b.1,
                "{usual:?}, at {blocks_per_second} {other:?}"
            );
        }
    }
}

// --- A channel that is measured from outside ---

const PIECE: Duration = Duration::from_millis(40);

fn observed(readings: impl IntoIterator<Item = f32>) -> ChannelLevel {
    let mut level = ChannelLevel::unknown();
    for db in readings {
        level.observe(db, PIECE);
    }
    level
}

#[test]
fn a_level_from_outside_is_known_after_three_pieces() {
    assert!(!observed([QUIET_DB; 2]).is_known());
    let level = observed([QUIET_DB; 3]);
    assert!(level.is_known());
    assert_level(&level, QUIET_DB);
}

#[test]
fn a_visit_with_an_unknown_level_settles() {
    let mut channel = Channel::new(BLOCK_RATES[0]);
    channel.land(Some(&observed([QUIET_DB; 2])));
    assert!(!channel.gate.is_ready());
    channel.land(Some(&observed([QUIET_DB; 3])));
    assert!(channel.gate.is_ready());
}

/// Louder for half a minute, as by the skirt of a strong neighbor, then
/// quieter by more and by less than what counts as a fall at once.
#[test]
fn a_level_from_outside_follows_a_fall_and_not_a_passing_rise() {
    let seconds = |seconds: usize, db: f32| std::iter::repeat_n(db, 25 * seconds);
    let mut level = observed(seconds(5, QUIET_DB).chain(seconds(30, QUIET_DB + 5.0)));
    assert_level(&level, QUIET_DB);
    for _ in 0..3 {
        level.observe(QUIETER_DB, PIECE);
    }
    assert_level(&level, QUIETER_DB);
    for db in seconds(61, QUIETER_DB + 2.0) {
        level.observe(db, PIECE);
    }
    assert_level(&level, QUIETER_DB + 2.0);
}

#[test]
fn nothing_is_learned_from_outside_while_there_are_no_samples() {
    let nothing = [f32::NEG_INFINITY, f32::NAN, -140.0];
    assert!(!observed(nothing.into_iter().cycle().take(100)).is_known());
}
