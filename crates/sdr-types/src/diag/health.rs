//! When the receiver's health gets a line.

use super::RateLimit;
use std::time::{Duration, Instant};

/// The levels are looked at once in this time.
pub const HEALTH_MEASURE_INTERVAL: Duration = Duration::from_millis(100);

/// The source has stalled when no block came for longer than this. An
/// RTL-SDR at its lowest rate has half a second between two transfers, so
/// [`HEALTH_MEASURE_INTERVAL`] would be too short.
pub const HEALTH_STALL: Duration = Duration::from_secs(1);

/// The time from one summary to the next.
pub const HEALTH_SUMMARY_INTERVAL: Duration = Duration::from_secs(5);

/// A level that has moved this far gets a line at once. It is four times
/// the power, and more than the 4 dB by which the threshold of an
/// auto-squelch moves each time its gate opens or closes.
pub const HEALTH_JUMP_DB: f32 = 6.0;

/// The most jump lines in one window of a [`RateLimit`], for the wideband
/// levels together, and again for those of the channel. A step in the middle
/// of a period takes one line. One late in a period can take both: only a
/// part of it is in the mean of that period, and the mean can jump again in
/// the next one.
pub const MAX_JUMP_LINES_PER_WINDOW: u32 = 2;

/// What was measured. A level that does not exist is `None`.
#[derive(Debug, Clone, Copy, Default)]
pub struct HealthLevels {
    /// The mean over the measuring interval, and its loudest block.
    pub wideband_db: Option<f32>,
    pub wideband_peak_db: Option<f32>,
    /// What the squelch measured, and what it compared that with.
    pub measured_db: Option<f32>,
    pub threshold_db: Option<f32>,
}

/// What a health line says beside the values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HealthLine {
    /// `summary`, `jump` or `stop`.
    pub reason: &'static str,
    /// The level that jumped: the name of its field without the unit.
    pub moved: Option<&'static str>,
    /// Where that level was before, and where it is now. See [`HealthLog`].
    pub from_db: Option<f32>,
    pub to_db: Option<f32>,
    /// The lowest and the highest mean of a period since the last summary,
    /// on whatever channel. A jump line has none.
    pub wideband_min_db: Option<f32>,
    pub wideband_max_db: Option<f32>,
    /// How many jumps got no line. See [`HealthLog`].
    pub suppressed: u64,
}

/// Decides when the receiver's health gets a line.
///
/// - `summary`: at the first look, and then on a fixed schedule. A summary
///   that comes late does not move the next one. After a silence longer
///   than an interval the schedule starts again.
/// - `jump`: a level has moved by at least [`HEALTH_JUMP_DB`] from its
///   reference. That is its value at its own last jump, written or not, or
///   at the last summary, whichever is later. A level that is absent keeps
///   its reference, and is compared with it when it is back. A level that
///   has none gets its first value as the next one: at the start, and that
///   of the channel after a new channel. After a new center it is the
///   second look that gives the wideband levels theirs.
/// - `stop`: the source has stopped, and there is something that no line
///   has told.
///
/// The wideband levels and those of the channel each have their own limit,
/// so neither hides the other. If both levels of a kind jump at once, one
/// line names the first, and the second is not counted. A jump over the
/// limit is counted and gets no line, also not later.
///
/// `suppressed` is that count, since the last line that told it: in a jump
/// line the jumps of its kind, in the other two those of both kinds.
#[derive(Debug)]
pub struct HealthLog {
    since: Option<Instant>,
    summary_due: Option<Instant>,
    wideband: Kind,
    channel: Kind,
    /// Whether the next levels can still be those of the center before.
    stale: bool,
    /// The lowest and the highest wideband mean since the last summary.
    range: Option<(f32, f32)>,
}

impl Default for HealthLog {
    fn default() -> Self {
        Self {
            since: None,
            summary_due: None,
            wideband: Kind::new(["wideband", "wideband_peak"]),
            channel: Kind::new(["measured", "threshold"]),
            stale: false,
            range: None,
        }
    }
}

impl HealthLog {
    /// Whether it is time to look at the levels: at the first block, and
    /// then when the period since the last look is over.
    #[must_use]
    pub fn is_due(&self, now: Instant) -> bool {
        self.since
            .is_none_or(|at| now.saturating_duration_since(at) >= HEALTH_MEASURE_INTERVAL)
    }

    /// Starts a new period, for one that was given up.
    pub fn restart(&mut self, now: Instant) {
        self.since = Some(now);
    }

    /// The wideband levels from now on are those of another center. The
    /// source can have samples of the last one in its queue, so the levels
    /// of the first period are no reference.
    pub fn center_changed(&mut self) {
        self.wideband.reference = [None; 2];
        self.stale = true;
    }

    /// The channel's levels from now on are those of another one.
    pub fn channel_changed(&mut self) {
        self.channel.reference = [None; 2];
    }

    /// Call when a period ends. Returns the lines to write, in order.
    pub fn observe(&mut self, levels: HealthLevels, now: Instant) -> [Option<HealthLine>; 3] {
        self.since = Some(now);
        self.widen(levels.wideband_db);
        let wideband = if std::mem::take(&mut self.stale) {
            [None; 2]
        } else {
            [levels.wideband_db, levels.wideband_peak_db]
        };
        let channel = [levels.measured_db, levels.threshold_db];
        let jumps = [
            self.wideband.observe(wideband, now),
            self.channel.observe(channel, now),
        ];
        let summary = self.summary_is_due(now).then(|| {
            self.wideband.refer_to(wideband);
            self.channel.refer_to(channel);
            self.line_without_jump("summary")
        });
        [jumps[0], jumps[1], summary]
    }

    /// Call when the source has stopped. `untold` says whether a block came
    /// after the last line, and `wideband_db` is the mean of a period that
    /// was not finished.
    pub fn stop(&mut self, untold: bool, wideband_db: Option<f32>) -> Option<HealthLine> {
        self.widen(wideband_db);
        let line = self.line_without_jump("stop");
        (untold || line.suppressed > 0).then_some(line)
    }

    fn widen(&mut self, level: Option<f32>) {
        let Some(level) = level else {
            return;
        };
        let (min, max) = self.range.unwrap_or((level, level));
        self.range = Some((min.min(level), max.max(level)));
    }

    fn line_without_jump(&mut self, reason: &'static str) -> HealthLine {
        let wideband = self.wideband.limit.take_suppressed();
        let channel = self.channel.limit.take_suppressed();
        let range = self.range.take();
        HealthLine {
            reason,
            moved: None,
            from_db: None,
            to_db: None,
            wideband_min_db: range.map(|(min, _)| min),
            wideband_max_db: range.map(|(_, max)| max),
            suppressed: wideband.saturating_add(channel),
        }
    }

    /// Whether a summary is due. If so, sets when the next one is.
    fn summary_is_due(&mut self, now: Instant) -> bool {
        let due = self.summary_due.unwrap_or(now);
        if now < due {
            return false;
        }
        let next = due + HEALTH_SUMMARY_INTERVAL;
        self.summary_due = Some(if next > now {
            next
        } else {
            now + HEALTH_SUMMARY_INTERVAL
        });
        true
    }
}

/// Two levels that share a limit.
#[derive(Debug)]
struct Kind {
    names: [&'static str; 2],
    reference: [Option<f32>; 2],
    /// Asked once for each jump, so it counts the jumps without a line.
    limit: RateLimit,
}

impl Kind {
    const fn new(names: [&'static str; 2]) -> Self {
        Self {
            names,
            reference: [None; 2],
            limit: RateLimit::per_window(MAX_JUMP_LINES_PER_WINDOW),
        }
    }

    fn observe(&mut self, levels: [Option<f32>; 2], now: Instant) -> Option<HealthLine> {
        let mut first = None;
        let references = self.reference.iter_mut().zip(self.names);
        for ((reference, name), level) in references.zip(levels) {
            let Some(level) = level else {
                continue;
            };
            let was = *reference.get_or_insert(level);
            if (level - was).abs() >= HEALTH_JUMP_DB {
                *reference = Some(level);
                first = first.or(Some((name, was, level)));
            }
        }
        let (moved, from_db, to_db) = first?;
        let suppressed = self.limit.admit(now)?;
        Some(HealthLine {
            reason: "jump",
            moved: Some(moved),
            from_db: Some(from_db),
            to_db: Some(to_db),
            wideband_min_db: None,
            wideband_max_db: None,
            suppressed,
        })
    }

    /// Later moves count from these levels.
    fn refer_to(&mut self, levels: [Option<f32>; 2]) {
        for (reference, level) in self.reference.iter_mut().zip(levels) {
            *reference = level.or(*reference);
        }
    }
}

#[cfg(test)]
mod tests;
