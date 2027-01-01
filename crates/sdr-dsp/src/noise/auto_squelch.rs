//! The automatic part of [`super::PowerSquelch`]: where its threshold comes
//! from while auto-squelch is on.
//!
//! It settles on a first estimate, with the gate held open. From then on it
//! learns the quiet level from the blocks that find the gate closed and leave
//! it closed. While the gate is open nothing moves, however long the
//! transmission is, with two limits: a gate that passes nothing but static
//! for some seconds, and a stuck gate (#1246). After either, the level that
//! the gate was open on is the quiet level.

use std::time::Duration;

use sdr_types::Complex;

use super::envelope::{MIN_WINDOW_SAMPLES, WindowPool};
use super::quiet_level::{
    OpenStretch, QuietLevel, STUCK_OPEN_SECONDS, STUCK_OPEN_SECONDS_WITHOUT_CARRIER,
};
use super::static_noise::StaticStretch;
use super::visit::{ChannelLevel, Visit};

/// Moving-average coefficient per block while auto-squelch settles.
///
/// Allows the noise floor to quickly reach the actual noise level from the
/// default initial estimate.
const NOISE_FLOOR_FAST_ALPHA: f32 = 0.3;

/// Initial noise floor estimate in dB (very low so squelch starts open
/// until enough samples have been observed).
pub(super) const NOISE_FLOOR_INITIAL_DB: f32 = -120.0;

/// Number of blocks after which the first estimate is considered settled
/// and the quiet level is learned from there.
pub const NOISE_FLOOR_SETTLE_BLOCKS: u32 = 50;

/// Cap the input to the settling EMA on large upward steps. With the
/// fast alpha this limits the rise to 0.9 dB per block. Independent
/// envelope measurements below can lift that estimate at handoff.
const NOISE_FLOOR_MAX_RISE_DB_PER_BLOCK: f32 = 3.0;

/// Margin above the quiet level (dB) for squelch-open threshold.
const AUTO_SQUELCH_OPEN_MARGIN_DB: f32 = 10.0;

/// Margin above the quiet level (dB) for squelch-close threshold (hysteresis).
///
/// Lower than the open margin so that once a signal opens the squelch,
/// it stays open until it drops closer to the quiet level.
const AUTO_SQUELCH_CLOSE_MARGIN_DB: f32 = 6.0;

/// Even if each valid read contains only one sample, warmup supplies
/// enough samples to measure at least one full window.
const _: () = assert!(MIN_WINDOW_SAMPLES <= NOISE_FLOOR_SETTLE_BLOCKS as usize);

/// A typical background level observed during the existing warmup.
struct NoiseCalibration {
    levels: [f32; NOISE_FLOOR_SETTLE_BLOCKS as usize],
    len: usize,
    pool: WindowPool,
}

impl NoiseCalibration {
    fn new() -> Self {
        Self {
            levels: [0.0; NOISE_FLOOR_SETTLE_BLOCKS as usize],
            len: 0,
            pool: WindowPool::new(),
        }
    }

    /// Take at most one estimate per valid read. A carrier can be present
    /// for the entire warmup, so ask for the background alone.
    #[allow(clippy::cast_possible_truncation)]
    fn observe(&mut self, input: &[Complex]) {
        if let Some(envelope) = self.pool.read(input) {
            self.levels[self.len] = envelope.background() as f32;
            self.len += 1;
        }
    }

    /// The median rejects short bursts and filter startup transients.
    fn median_db(&mut self) -> f32 {
        let (_, median, _) =
            self.levels[..self.len].select_nth_unstable_by(self.len / 2, f32::total_cmp);
        20.0 * median.max(f32::MIN_POSITIVE).log10()
    }
}

/// One block of samples, as [`AutoSquelch::learn`] takes it.
pub(super) struct Block<'a> {
    pub(super) level_db: f32,
    pub(super) duration: Duration,
    pub(super) samples: &'a [Complex],
}

/// The state of auto-squelch on one channel, at one level of the background.
pub(super) struct AutoSquelch {
    /// Number of blocks measured so far, to tell when settling ends.
    settle_count: u32,
    calibration: NoiseCalibration,
    /// While settling, this is no more than the estimate so far.
    quiet: QuietLevel,
    open_stretch: OpenStretch<STUCK_OPEN_SECONDS>,
    /// Whether signals of the mode have a carrier. If not, `static_stretch`
    /// stays empty.
    carrier_expected: bool,
    static_stretch: StaticStretch,
    /// Only while a scan is on the channel.
    visit: Option<Visit>,
}

impl AutoSquelch {
    pub(super) fn new() -> Self {
        Self {
            settle_count: 0,
            calibration: NoiseCalibration::new(),
            quiet: QuietLevel::starting_from(NOISE_FLOOR_INITIAL_DB),
            open_stretch: OpenStretch::new(),
            carrier_expected: false,
            static_stretch: StaticStretch::new(),
            visit: None,
        }
    }

    /// Start on another channel: with what is known of it, or settle. The
    /// samples of the first `stale` are not learned from.
    pub(super) fn begin_visit(&mut self, known: Option<&ChannelLevel>, stale: Duration) {
        self.forget();
        self.visit = Some(Visit::new(known, stale));
        if let Some(known) = known {
            self.quiet.clone_from(known.quiet());
            self.settle_count = NOISE_FLOOR_SETTLE_BLOCKS + 1;
        }
    }

    /// Go on without the rules for a visit. Returns what is known of the
    /// channel, unless the gate has not settled.
    pub(super) fn end_visit(&mut self) -> Option<ChannelLevel> {
        let visit = self.visit.take()?;
        self.is_ready()
            .then(|| visit.into_level(self.quiet.clone()))
            .flatten()
    }

    /// Settle again. What to expect of the mode is not a reading, and stays.
    pub(super) fn forget(&mut self) {
        *self = Self {
            carrier_expected: self.carrier_expected,
            ..Self::new()
        };
    }

    pub(super) fn set_carrier_expected(&mut self, expected: bool) {
        if expected != self.carrier_expected {
            self.carrier_expected = expected;
            self.open_stretch.clear();
            self.static_stretch.clear();
        }
    }

    /// Forget all readings, but keep the level as the one to start from.
    pub(super) fn restart_tracking(&mut self) {
        self.quiet.restart_from(self.quiet.level_db());
        self.open_stretch.clear();
        self.static_stretch.clear();
    }

    pub(super) fn is_ready(&self) -> bool {
        self.settle_count > NOISE_FLOOR_SETTLE_BLOCKS
    }

    pub(super) fn settle_count(&self) -> u32 {
        self.settle_count
    }

    pub(super) fn noise_floor_db(&self) -> f32 {
        self.quiet.level_db()
    }

    /// The level that this block must reach to pass a gate that is `open`.
    pub(super) fn threshold_db(&mut self, input: &[Complex], measured_db: f32, open: bool) -> f32 {
        let settling = self.settle_count < NOISE_FLOOR_SETTLE_BLOCKS;
        self.settle_count = self.settle_count.saturating_add(1);
        if settling {
            self.settle(input, measured_db);
            // Pass audio through, so that users don't experience a silent
            // startup period.
            return f32::NEG_INFINITY;
        }
        if !open {
            // A block without a level closes the gate and is not learned
            // from, so the stretch before it is still here.
            self.open_stretch.clear();
            self.static_stretch.clear();
        }
        if let Some(typical_db) = self.take_mistaken_db() {
            self.quiet.restart_from(typical_db);
            // As if the gate had been closed: hysteresis would keep it open
            // on a signal that is only a little louder than this one was.
            return typical_db + AUTO_SQUELCH_OPEN_MARGIN_DB;
        }
        let margin_db = if open {
            AUTO_SQUELCH_CLOSE_MARGIN_DB
        } else {
            AUTO_SQUELCH_OPEN_MARGIN_DB
        };
        self.quiet.level_db() + margin_db
    }

    /// The level that the gate was open on, if it was so by mistake: on
    /// static, or for so long that it is taken for stuck. Whatever comes
    /// next, also if it keeps the gate open, starts both counts again.
    fn take_mistaken_db(&mut self) -> Option<f32> {
        let stuck_seconds = if self.carrier_expected {
            STUCK_OPEN_SECONDS
        } else {
            STUCK_OPEN_SECONDS_WITHOUT_CARRIER
        };
        let static_db = self.static_stretch.take_typical_db();
        let typical_db = static_db.or_else(|| self.open_stretch.take_typical_db(stuck_seconds))?;
        if let Some(visit) = &mut self.visit {
            // Without a carrier in the mode, that is as far as it can tell.
            visit.corrected(static_db.is_some() || !self.carrier_expected);
        }
        self.static_stretch.clear();
        self.open_stretch.clear();
        Some(typical_db)
    }

    /// Learn from a block after the decision about it. A block that opened or
    /// closed the gate is part signal, part background, and tells nothing
    /// about the quiet level.
    pub(super) fn learn(&mut self, block: &Block, was_open: bool, open: bool) {
        let &Block {
            level_db,
            duration,
            samples,
        } = block;
        // Counted from the hop, so also while the gate is open or settles.
        let usable = self
            .visit
            .as_mut()
            .is_none_or(|visit| visit.can_learn(level_db, duration));
        if !self.is_ready() {
            return;
        }
        if !(was_open && open) {
            self.open_stretch.clear();
            self.static_stretch.clear();
        }
        if open {
            self.open_stretch.observe(level_db, duration);
            if self.carrier_expected {
                self.static_stretch.observe(samples, level_db, duration);
            }
        } else if !was_open && usable {
            self.quiet.observe(level_db, duration);
            if let Some(visit) = &mut self.visit {
                visit.check(&mut self.quiet, level_db, duration);
            }
        }
    }

    fn settle(&mut self, input: &[Complex], measured_db: f32) {
        let so_far_db = self.quiet.level_db();
        let capped_db = if measured_db > so_far_db + AUTO_SQUELCH_OPEN_MARGIN_DB * 2.0 {
            so_far_db + NOISE_FLOOR_MAX_RISE_DB_PER_BLOCK
        } else {
            measured_db
        };
        let mut floor_db =
            NOISE_FLOOR_FAST_ALPHA.mul_add(capped_db, (1.0 - NOISE_FLOOR_FAST_ALPHA) * so_far_db);

        self.calibration.observe(input);
        // The capped estimate alone can still be tens of dB below a loud
        // background on the first measured block (#1172).
        if self.settle_count == NOISE_FLOOR_SETTLE_BLOCKS {
            floor_db = floor_db.max(self.calibration.median_db());
        }
        self.quiet.restart_from(floor_db);
    }
}
