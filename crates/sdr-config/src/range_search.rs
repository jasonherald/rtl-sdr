//! Opt-in NFM Range Search preferences. Load on the control side, send only
//! a validated grid and its displayed-Hz exclusions to the receiver. Keep
//! this section absent from config defaults so a malformed or future section
//! can be reported intact, without any automatic merge or repair.

use crate::ConfigManager;
use sdr_types::ConfigError;
use sdr_types::range::{FrequencyGrid, RangeError};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod storage;
use storage::GridKey;

const KEY: &str = "range_search";
/// Only grids with explicit lockouts take a slot.
pub const MAX_LOCKED_GRIDS: usize = 128;
/// Total saved frequencies across all grids.
pub const MAX_LOCKOUTS: usize = 4096;

#[derive(Debug, thiserror::Error)]
pub enum PreferencesError {
    #[error("Unsupported Range Search settings version {0}")]
    Version(u64),
    #[error("Malformed Range Search settings or lockouts")]
    Malformed,
    #[error("Invalid Range Search settings: {0}")]
    Invalid(#[from] serde_json::Error),
    #[error(transparent)]
    Grid(#[from] RangeError),
    #[error("Select a valid search range first")]
    NoGrid,
    #[error("{0} Hz is outside this search grid")]
    OffGrid(u64),
    #[error(
        "Range Search storage limit exceeded ({MAX_LOCKED_GRIDS} grids, {MAX_LOCKOUTS} lockouts). Unlock frequencies before saving"
    )]
    Limit,
    #[error("Range Search preferences changed elsewhere. Reload before saving")]
    Conflict,
    #[error("Settings are in memory only")]
    InMemory,
    #[error(transparent)]
    Save(#[from] ConfigError),
}

/// One control-side editor. Only validated settings and deliberate changes
/// to lockouts are representable here. There is no running or owner state.
#[derive(Debug)]
pub struct RangePreferences {
    grid: Option<FrequencyGrid>,
    exclusions: BTreeMap<GridKey, BTreeSet<u64>>,
    original: Option<Value>,
    unsaved: Arc<AtomicBool>,
}

impl ConfigManager {
    /// Missing settings mean a fresh install. Invalid settings fail the
    /// entire read, including corrupt exclusions on a different grid.
    pub fn range_search(&self) -> Result<RangePreferences, PreferencesError> {
        self.read(|root| match root.get(KEY) {
            Some(section) => storage::decode(section),
            None => Ok(RangePreferences {
                grid: None,
                exclusions: BTreeMap::new(),
                original: None,
                unsaved: Arc::default(),
            }),
        })
    }
}

impl RangePreferences {
    pub fn grid(&self) -> Option<FrequencyGrid> {
        self.grid
    }

    pub fn select(&mut self, grid: FrequencyGrid) {
        self.mark_changed(self.grid != Some(grid));
        self.grid = Some(grid);
    }

    /// The current grid's exclusions, in ascending displayed Hz.
    pub fn lockouts(&self) -> &BTreeSet<u64> {
        self.lockouts_for(self.grid)
    }

    /// Preview a different range without changing the active grid or dirty flag.
    pub fn lockouts_for(&self, grid: Option<FrequencyGrid>) -> &BTreeSet<u64> {
        static EMPTY: BTreeSet<u64> = BTreeSet::new();
        grid.and_then(|g| self.exclusions.get(&GridKey::from(g)))
            .unwrap_or(&EMPTY)
    }

    fn key_for(&self, hz: u64) -> Result<GridKey, PreferencesError> {
        let grid = self.grid.ok_or(PreferencesError::NoGrid)?;
        if !grid.contains_hz(hz) {
            return Err(PreferencesError::OffGrid(hz));
        }
        Ok(GridKey::from(grid))
    }

    /// Apply locally first. A storage limit or failed save never re-enables
    /// this channel in a live session.
    pub fn lock_out(&mut self, hz: u64) -> Result<bool, PreferencesError> {
        let key = self.key_for(hz)?;
        let changed = self.exclusions.entry(key).or_default().insert(hz);
        self.mark_changed(changed);
        Ok(changed)
    }

    pub fn unlock(&mut self, hz: u64) -> Result<bool, PreferencesError> {
        let key = self.key_for(hz)?;
        let Some(group) = self.exclusions.get_mut(&key) else {
            return Ok(false);
        };
        let changed = group.remove(&hz);
        if group.is_empty() {
            self.exclusions.remove(&key);
        }
        self.mark_changed(changed);
        Ok(changed)
    }

    /// Explicit bulk action. Other ranges always keep their exclusions.
    pub fn clear_current_lockouts(&mut self) -> bool {
        let changed = self
            .grid
            .is_some_and(|grid| self.exclusions.remove(&GridKey::from(grid)).is_some());
        self.mark_changed(changed);
        changed
    }

    fn mark_changed(&mut self, changed: bool) {
        if changed {
            // A flush already in flight can only clear its own revision.
            self.unsaved = Arc::new(AtomicBool::new(true));
        }
    }

    /// Keep the unsaved indicator visible until a save succeeds.
    pub fn unsaved(&self) -> bool {
        self.unsaved.load(Ordering::Acquire)
    }

    /// Call from the configuration owner, outside the DSP thread. A failed
    /// flush leaves the normal auto-save retry in place. The editor retains
    /// its pending changes for an explicit retry as well.
    pub fn save(&mut self, config: &ConfigManager) -> Result<(), PreferencesError> {
        if !self.unsaved() {
            return Ok(());
        }
        self.stage(config)?;
        config.flush()?;
        self.unsaved.store(false, Ordering::Release);
        Ok(())
    }

    /// Update the shared in-memory settings immediately, then run the returned
    /// flush on a worker. Even if the panel closes, the normal quit flush
    /// sees every edit and an older completion cannot clear a newer edit.
    pub fn prepare_save(
        &mut self,
        config: Arc<ConfigManager>,
    ) -> Result<
        impl FnOnce() -> Result<(), PreferencesError> + Send + 'static + use<>,
        PreferencesError,
    > {
        self.stage(&config)?;
        let pending = Arc::clone(&self.unsaved);
        Ok(move || {
            config.flush()?;
            pending.store(false, Ordering::Release);
            Ok(())
        })
    }

    fn stage(&mut self, config: &ConfigManager) -> Result<(), PreferencesError> {
        if !self.unsaved() {
            return Ok(());
        }
        if config.is_in_memory() {
            return Err(PreferencesError::InMemory);
        }
        let next = storage::encode(self)?;
        config.write(|root| {
            if !root.is_object() || root.get(KEY) != self.original.as_ref() {
                return Err(PreferencesError::Conflict);
            }
            root[KEY] = next.clone();
            Ok(())
        })?;
        self.original = Some(next);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
