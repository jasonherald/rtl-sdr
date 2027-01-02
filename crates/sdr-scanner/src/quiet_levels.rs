//! What a scanner remembers of how loud its channels are while nobody
//! transmits, for auto-squelch (#1246). The sequential scanner learns it from
//! its visits, a cluster scan from the spectrum of its windows.
//!
//! The levels hold for one setting of the receiver. Whoever changes its gain,
//! its rates or anything else that scales the signal has to call
//! [`QuietLevels::clear`].

use std::collections::HashMap;
use std::time::Duration;

use sdr_dsp::noise::ChannelLevel;
use sdr_types::DemodMode;

use crate::ScannerChannel;

/// More than a scan list has as a rule. An entry has about 400 bytes.
const MAX_CHANNELS: usize = 1_024;

/// A level that is further below the one of its last rise than this has fallen
/// again. One that stays the same varies by less.
const FALL_DB: f32 = 3.0;

/// What the level of a channel depends on, for one setting of the receiver.
/// The mode has its own filter and sample rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LevelKey {
    frequency_hz: u64,
    mode: DemodMode,
    bandwidth_bits: u64,
}

impl LevelKey {
    #[must_use]
    pub fn frequency_hz(&self) -> u64 {
        self.frequency_hz
    }

    #[must_use]
    pub fn of(channel: &ScannerChannel) -> Self {
        Self::new(
            channel.frequency_hz(),
            channel.demod_mode,
            channel.bandwidth,
        )
    }

    #[must_use]
    pub fn new(frequency_hz: u64, mode: DemodMode, bandwidth: f64) -> Self {
        Self {
            frequency_hz,
            mode,
            bandwidth_bits: bandwidth.to_bits(),
        }
    }
}

struct Entry {
    level: ChannelLevel,
    last_visit: u64,
}

/// The level of each channel that was heard at the present setting of the
/// receiver. Not kept between sessions.
#[derive(Default)]
pub struct QuietLevels {
    entries: HashMap<LevelKey, Entry>,
    visits: u64,
    /// The last channel whose background got louder, and its level then.
    rose_on: Option<(LevelKey, f32)>,
}

impl QuietLevels {
    /// The level of the channel at `key`, if it was visited.
    #[must_use]
    pub fn get(&self, key: &LevelKey) -> Option<&ChannelLevel> {
        self.entries.get(key).map(|entry| &entry.level)
    }

    /// Keep what a visit has learned.
    ///
    /// A background that got louder can be so on all channels: another
    /// antenna, or an amplifier before it. Each of them would then play some
    /// seconds of static. So the others are forgotten, and settle again. Not
    /// if the same channel was the last one that said so, and was quieter in
    /// between: then it is the channel, and it would empty the table time and
    /// again.
    ///
    /// Returns how many others were forgotten.
    pub fn remember(&mut self, key: LevelKey, level: ChannelLevel) -> usize {
        let mut forgotten = 0;
        if level.background_rose() {
            if !self.comes_and_goes(&key) {
                self.entries.remove(&key);
                forgotten = self.entries.len();
                self.entries.clear();
            }
            self.rose_on = Some((key, level.level_db()));
        }
        if !self.entries.contains_key(&key) {
            self.make_room();
        }
        self.visits += 1;
        let last_visit = self.visits;
        self.entries.insert(key, Entry { level, last_visit });
        forgotten
    }

    /// Whether the last rise was on this channel too, and did not last.
    fn comes_and_goes(&self, key: &LevelKey) -> bool {
        self.rose_on.is_some_and(|(last, risen_db)| {
            let lasts = |now: &ChannelLevel| now.level_db() >= risen_db - FALL_DB;
            last == *key && !self.get(key).is_some_and(lasts)
        })
    }

    /// Learn from a reading of a channel that nobody visits. See
    /// [`ChannelLevel::observe`]. With a full table, a channel that is not in
    /// it stays out: the others are measured all the time too, and would push
    /// each other out.
    pub fn observe(&mut self, key: LevelKey, level_db: f32, duration: Duration) {
        let full = self.entries.len() >= MAX_CHANNELS;
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.level.observe(level_db, duration);
        } else if !full {
            let mut level = ChannelLevel::unknown();
            level.observe(level_db, duration);
            let last_visit = self.visits;
            self.entries.insert(key, Entry { level, last_visit });
        }
    }

    /// Forget all levels. They were learned at another setting.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.rose_on = None;
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Drop the channel that was not visited for the longest time.
    fn make_room(&mut self) {
        if self.entries.len() < MAX_CHANNELS {
            return;
        }
        let oldest = self.entries.iter().min_by_key(|(_, e)| e.last_visit);
        if let Some(key) = oldest.map(|(key, _)| *key) {
            self.entries.remove(&key);
        }
    }
}

#[cfg(test)]
mod tests;
