//! How loud the channels of a window are while nobody transmits, for the
//! squelch of a path that is made once a call is there (#1246).

use super::ClusterDetector;
use crate::ScannerChannel;
use crate::quiet_levels::{LevelKey, QuietLevels};
use std::collections::HashSet;
use std::time::Duration;

pub(super) struct Levels {
    pub(super) table: QuietLevels,
    /// The slots of the detector that are measured. Entries of the list that
    /// share a channel have one, or its time would count twice.
    watched: Vec<(usize, LevelKey)>,
    look: Duration,
}

impl Levels {
    pub(super) fn new(
        table: QuietLevels,
        channels: &[ScannerChannel],
        detector: &ClusterDetector,
    ) -> Self {
        let mut seen = HashSet::new();
        let watched = detector
            .activity
            .iter()
            .enumerate()
            .map(|(slot, entry)| (slot, LevelKey::of(&channels[entry.channel_index])))
            .filter(|(_, key)| seen.insert(*key))
            .collect();
        Self {
            table,
            watched,
            look: detector.look(),
        }
    }

    pub(super) fn into_table(self) -> QuietLevels {
        self.table
    }

    /// Call after each look of the detector.
    pub(super) fn observe(&mut self, detector: &ClusterDetector) {
        for &(slot, key) in &self.watched {
            if let Some(level_db) = detector.quiet_level_db(slot) {
                self.table.observe(key, level_db, self.look);
            }
        }
    }
}

#[cfg(test)]
mod tests;
