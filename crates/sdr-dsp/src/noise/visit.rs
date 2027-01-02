//! What auto-squelch does differently on a channel that a scan comes back to.
//!
//! The scan keeps a [`ChannelLevel`] for each of its channels and gives it
//! back on the next visit, so the gate knows the channel from the first block
//! on (#1246). A visit can be much shorter than the second that the tracker
//! takes for one reading, so what it has of an unfinished one goes on in the
//! next visit.

use std::time::Duration;

use super::PowerSquelch;
use super::quiet_level::{IntervalMeter, PIECE, QuietLevel};

/// How many of the last pieces of 40 ms a fall is judged by. Once three of
/// them are lower it is one, so on the second visit: a visit of the usual
/// length has two. A dropout or a fade of 80 ms does not reach the median.
const PIECES_PER_CHECK: usize = 5;

/// A check that is further below the level than this says that it has fallen.
/// Behind a filter of only 500 Hz, noise varies by about half a decibel from
/// one check to the next.
const FALL_DB: f32 = 3.0;

/// No receiver is so quiet. Samples below this were made up for lost ones.
const SILENCE_DB: f32 = -130.0;

/// How loud one channel is while nobody transmits, and the readings that say
/// so. It holds only at the gain, the rates and the filters that it was
/// learned with.
#[derive(Clone)]
pub struct ChannelLevel {
    quiet: QuietLevel,
    check: Check,
    corrected: bool,
    background_rose: bool,
}

impl ChannelLevel {
    /// Of a channel that is measured while no gate listens to it, before the
    /// first reading. See [`Self::observe`].
    #[must_use]
    pub fn unknown() -> Self {
        Self {
            // So that the first check is a fall, and is taken at once.
            quiet: QuietLevel::starting_from(f32::INFINITY),
            check: Check::new(),
            corrected: false,
            background_rose: false,
        }
    }

    /// Whether there were enough readings for a level.
    #[must_use]
    pub fn is_known(&self) -> bool {
        self.quiet.level_db().is_finite()
    }

    /// Learn from a reading of the quiet channel, by the same rules as the
    /// gate. `level_db` has to be what [`PowerSquelch`] would measure: the
    /// mean amplitude behind the channel's filter. The level is known after
    /// three pieces of 40 ms.
    pub fn observe(&mut self, level_db: f32, duration: Duration) {
        if level_db > SILENCE_DB {
            self.quiet.observe(level_db, duration);
            self.check.catch_fall(&mut self.quiet, level_db, duration);
        }
    }

    /// A visit has to leave this much for the channel to teach anything. What
    /// is shorter is not kept for the next one.
    pub const SHORTEST_READING: Duration = PIECE;

    #[must_use]
    pub fn level_db(&self) -> f32 {
        self.quiet.level_db()
    }

    /// Whether the gate was open by mistake in the last visit, and has given
    /// the channel a new level.
    #[must_use]
    pub fn was_corrected(&self) -> bool {
        self.corrected
    }

    /// Whether the last visit found the gate open on the background alone.
    /// If that got louder, it can be so on other channels too.
    #[must_use]
    pub fn background_rose(&self) -> bool {
        self.background_rose
    }

    pub(super) fn quiet(&self) -> &QuietLevel {
        &self.quiet
    }
}

/// The last readings of a channel with the gate closed, over all visits.
#[derive(Clone)]
struct Check {
    piece: IntervalMeter<1>,
    /// A ring. Infinite until there is a reading, so that it is no fall.
    recent_db: [f32; PIECES_PER_CHECK],
    next: usize,
}

impl Check {
    fn new() -> Self {
        Self {
            piece: IntervalMeter::new(),
            recent_db: [f32::INFINITY; PIECES_PER_CHECK],
            next: 0,
        }
    }

    /// Compare the level with a reading that has just entered it. A fall is
    /// taken at once, since a level that is too high mutes calls. A rise has
    /// to wait for the tracker: it can be a weak call.
    fn catch_fall(&mut self, quiet: &mut QuietLevel, level_db: f32, duration: Duration) {
        self.observe(level_db, duration, |typical_db| {
            if typical_db < quiet.level_db() - FALL_DB {
                quiet.take_early(typical_db);
            }
        });
    }

    /// Passes the typical level after each piece to `finished`.
    fn observe(&mut self, level_db: f32, duration: Duration, mut finished: impl FnMut(f32)) {
        let Self {
            piece,
            recent_db,
            next,
        } = self;
        piece.observe(level_db, duration, |piece_db| {
            recent_db[*next] = piece_db;
            *next = (*next + 1) % PIECES_PER_CHECK;
            let mut sorted_db = *recent_db;
            sorted_db.sort_unstable_by(f32::total_cmp);
            finished(sorted_db[PIECES_PER_CHECK / 2]);
        });
    }
}

/// What is different in the time from one hop to the next.
pub(super) struct Visit {
    /// How much is still to come of what can be from the channel before.
    stale: Duration,
    check: Check,
    corrected: bool,
    background_rose: bool,
}

impl Visit {
    pub(super) fn new(known: Option<&ChannelLevel>, stale: Duration) -> Self {
        Self {
            stale,
            check: known.map_or_else(Check::new, |known| known.check.clone()),
            corrected: false,
            background_rose: false,
        }
    }

    /// The gate was open by mistake and has a new level: `background_rose`,
    /// unless it was a carrier. What was heard before is not a fall from it.
    pub(super) fn corrected(&mut self, background_rose: bool) {
        self.corrected = true;
        self.background_rose |= background_rose;
        self.check = Check::new();
    }

    /// Whether the level can be learned from a block that is this loud and
    /// this long. Call it once for each block.
    pub(super) fn can_learn(&mut self, level_db: f32, duration: Duration) -> bool {
        let stale = !self.stale.is_zero();
        self.stale = self.stale.saturating_sub(duration);
        !stale && level_db > SILENCE_DB
    }

    /// See [`Check::catch_fall`].
    pub(super) fn check(&mut self, quiet: &mut QuietLevel, level_db: f32, duration: Duration) {
        self.check.catch_fall(quiet, level_db, duration);
    }

    /// What to keep for the next visit.
    pub(super) fn into_level(mut self, quiet: QuietLevel) -> Option<ChannelLevel> {
        // A piece of two visits would be a mix of then and now.
        self.check.piece = IntervalMeter::new();
        (quiet.level_db() > SILENCE_DB).then_some(ChannelLevel {
            quiet,
            check: self.check,
            corrected: self.corrected,
            background_rose: self.background_rose,
        })
    }
}

/// The part for a scan that remembers its channels. All of it does nothing
/// while auto-squelch is off.
impl PowerSquelch {
    /// Start on another channel. With a level that is `known` from an earlier
    /// visit, the gate decides on the next block already. Without one it
    /// settles, as after [`Self::rearm_auto_squelch`].
    ///
    /// The samples of the first `stale` can still be from the channel before.
    /// The gate passes or mutes them as any other, but learns nothing from
    /// them.
    pub fn begin_visit(&mut self, known: Option<&ChannelLevel>, stale: Duration) {
        if self.auto_squelch {
            let known = known.filter(|known| known.is_known());
            self.auto.begin_visit(known, stale);
            // Not the margin for a gate that a call has opened.
            self.open = false;
        }
    }

    /// End the visit, and go on as if the channel was chosen by hand. Returns
    /// what is known of the channel, for the next visit. `None` if nothing
    /// is, or if auto-squelch was started again since [`Self::begin_visit`].
    pub fn end_visit(&mut self) -> Option<ChannelLevel> {
        self.auto.end_visit().filter(|_| self.auto_squelch)
    }
}
