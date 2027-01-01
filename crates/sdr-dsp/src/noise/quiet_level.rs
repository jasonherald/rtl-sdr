//! How loud a channel is while nobody transmits, learned over time.
//!
//! Both trackers cut the readings into equal pieces of time and take the
//! median of each second, so that the result does not depend on how the
//! signal was divided into blocks (#1246).

use std::time::Duration;

/// The level of one piece is its mean amplitude, as if it had come as one
/// block. 40 ms average out the noise of a single short block, and are short
/// enough that a click or a lost buffer spoils one or two of the pieces.
pub(super) const PIECE: Duration = Duration::from_millis(40);

/// So an interval is one second. The quiet level follows a fall once an
/// interval holds more of the new level than of the old one, so after 1.5
/// intervals at the latest. The count is odd, so there is one piece in the
/// middle.
const PIECES_PER_INTERVAL: usize = 25;

/// Seconds, of one interval each. The quiet level rises only after this long
/// with the gate closed. That is longer than most signals that are too weak
/// to open the gate, and short enough that a background that got louder is
/// learned before it becomes a nuisance.
const QUIET_WINDOW_SECONDS: usize = 60;

/// Seconds, of one interval each. A gate that has been open for so long
/// without a break is taken for stuck: on a carrier that never goes away, or
/// on a background that was estimated too low (#348). Few transmissions last
/// two minutes.
pub(super) const STUCK_OPEN_SECONDS: usize = 120;

/// The same for a mode whose signals have no carrier, such as SSB. There
/// static cannot be told from speech, so the time has to be short for the
/// one and long for the other. What it costs: a transmission that keeps the
/// gate open for longer, without a pause, is muted from then on. That was so
/// before #1246 too, and is kept on purpose until the two can be told apart.
pub(super) const STUCK_OPEN_SECONDS_WITHOUT_CARRIER: usize = 10;

/// A longer reading tells no more: it fills every tracker here, of which the
/// stuck gate has the longest. This bounds the work for one block.
const LONGEST_READING: Duration = Duration::from_secs(STUCK_OPEN_SECONDS as u64);

/// Cuts readings into intervals of so many pieces, a second as a rule, and
/// gives the typical level of each.
#[derive(Clone)]
pub(super) struct IntervalMeter<const PIECES: usize = PIECES_PER_INTERVAL> {
    /// Mean amplitudes of the finished pieces of the current interval.
    pieces: [f32; PIECES],
    len: usize,
    /// The unfinished piece: its length so far, and its amplitude times that.
    duration: Duration,
    amplitude_seconds: f32,
}

impl<const PIECES: usize> IntervalMeter<PIECES> {
    pub(super) fn new() -> Self {
        Self {
            pieces: [0.0; PIECES],
            len: 0,
            duration: Duration::ZERO,
            amplitude_seconds: 0.0,
        }
    }

    fn clear(&mut self) {
        self.len = 0;
        self.duration = Duration::ZERO;
        self.amplitude_seconds = 0.0;
    }

    /// Add a reading, and pass the level of each interval that it completes
    /// to `finished`.
    pub(super) fn observe(
        &mut self,
        level_db: f32,
        duration: Duration,
        mut finished: impl FnMut(f32),
    ) {
        let amplitude = 10_f32.powf(level_db / 20.0);
        let mut left = duration.min(LONGEST_READING);
        loop {
            let part = left.min(PIECE.saturating_sub(self.duration));
            left = left.saturating_sub(part);
            self.duration += part;
            self.amplitude_seconds += amplitude * part.as_secs_f32();
            if self.duration < PIECE {
                return;
            }
            self.pieces[self.len] = self.amplitude_seconds / PIECE.as_secs_f32();
            self.len += 1;
            self.duration = Duration::ZERO;
            self.amplitude_seconds = 0.0;
            if self.len == self.pieces.len() {
                self.len = 0;
                finished(self.typical_db());
            }
        }
    }

    /// The median of a full interval. Of 25 pieces, up to twelve, almost half
    /// a second, can be silent or loud before it is one of them.
    fn typical_db(&mut self) -> f32 {
        let middle = self.pieces.len() / 2;
        let (_, median, _) = self.pieces.select_nth_unstable_by(middle, f32::total_cmp);
        20.0 * median.max(f32::MIN_POSITIVE).log10()
    }
}

/// The lowest typical level of the last [`QUIET_WINDOW_SECONDS`] of readings.
///
/// Feed it only while the channel is quiet. The time in between does not
/// count, so the window does not run empty during a long transmission. On a
/// busy channel it is therefore longer than that by the clock.
#[derive(Clone)]
pub(super) struct QuietLevel {
    level_db: f32,
    meter: IntervalMeter,
    /// A ring of the levels of the last intervals.
    recent_db: [f32; QUIET_WINDOW_SECONDS],
    len: usize,
    next: usize,
}

impl QuietLevel {
    /// Start from a guess, which the first full interval replaces.
    pub(super) fn starting_from(level_db: f32) -> Self {
        Self {
            level_db,
            meter: IntervalMeter::new(),
            recent_db: [level_db; QUIET_WINDOW_SECONDS],
            len: 0,
            next: 0,
        }
    }

    pub(super) fn restart_from(&mut self, level_db: f32) {
        self.level_db = level_db;
        self.meter.clear();
        self.len = 0;
        self.next = 0;
    }

    pub(super) fn level_db(&self) -> f32 {
        self.level_db
    }

    pub(super) fn observe(&mut self, level_db: f32, duration: Duration) {
        let Self {
            level_db: lowest_db,
            meter,
            recent_db,
            len,
            next,
        } = self;
        meter.observe(level_db, duration, |typical_db| {
            *lowest_db = push(recent_db, len, next, typical_db);
        });
    }

    /// Take a level that was heard for less than an interval for a whole
    /// one, and start the next interval.
    pub(super) fn take_early(&mut self, typical_db: f32) {
        self.meter.clear();
        self.level_db = push(
            &mut self.recent_db,
            &mut self.len,
            &mut self.next,
            typical_db,
        );
    }
}

/// Add a level to the ring of the last ones, and return the lowest of them.
fn push(ring: &mut [f32], len: &mut usize, next: &mut usize, level_db: f32) -> f32 {
    ring[*next] = level_db;
    *next = (*next + 1) % ring.len();
    *len = (*len + 1).min(ring.len());
    ring[..*len].iter().copied().fold(f32::INFINITY, f32::min)
}

/// The levels since the gate opened, for as long as it stays open: one for
/// each of the intervals, which are seconds, and no more than `LONGEST`.
pub(super) struct OpenStretch<const LONGEST: usize> {
    meter: IntervalMeter,
    intervals_db: [f32; LONGEST],
    len: usize,
}

impl<const LONGEST: usize> OpenStretch<LONGEST> {
    pub(super) fn new() -> Self {
        Self {
            meter: IntervalMeter::new(),
            intervals_db: [0.0; LONGEST],
            len: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        self.meter.clear();
        self.len = 0;
    }

    pub(super) fn observe(&mut self, level_db: f32, duration: Duration) {
        self.meter.observe(level_db, duration, |typical_db| {
            if let Some(interval) = self.intervals_db.get_mut(self.len) {
                *interval = typical_db;
                self.len += 1;
            }
        });
    }

    /// The typical level of the stretch, once it is `seconds` long, which is
    /// at most `LONGEST`. Ends the stretch.
    pub(super) fn take_typical_db(&mut self, seconds: usize) -> Option<f32> {
        if self.len < seconds {
            return None;
        }
        let levels_db = &mut self.intervals_db[..self.len];
        let (_, median, _) = levels_db.select_nth_unstable_by(self.len / 2, f32::total_cmp);
        let median = *median;
        self.clear();
        Some(median)
    }
}
