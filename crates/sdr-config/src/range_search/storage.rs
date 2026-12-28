//! Strict V1 wire format. Only NFM is supported, both for the current
//! selection and for previously saved grids.

use super::{MAX_LOCKED_GRIDS, MAX_LOCKOUTS, PreferencesError, RangePreferences};
use sdr_types::range::{FrequencyGrid, RangeError, RangeSettings};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const VERSION: u64 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u64,
    mode: Mode,
    settings: RangeSettings,
    lockouts: Vec<Group>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Nfm,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    grid: GridKey,
    channels_hz: BTreeSet<u64>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GridKey {
    lower_hz: u64,
    upper_hz: u64,
    spacing_hz: u32,
    mode: Mode,
}

impl From<FrequencyGrid> for GridKey {
    fn from(grid: FrequencyGrid) -> Self {
        let s = grid.settings();
        Self {
            lower_hz: s.lower_hz,
            upper_hz: s.upper_hz,
            spacing_hz: s.spacing_hz,
            mode: Mode::Nfm,
        }
    }
}

impl GridKey {
    fn validate(self) -> Result<FrequencyGrid, RangeError> {
        // Filter width isn't part of grid identity. Use a legal width even
        // for historical grids narrower than today's default NFM filter.
        let mut s = RangeSettings::new(self.lower_hz, self.upper_hz);
        s.spacing_hz = self.spacing_hz;
        s.bandwidth_hz = s.bandwidth_hz.min(self.spacing_hz);
        s.grid()
    }
}

fn check_format(section: &Value) -> Result<(), PreferencesError> {
    let version = section["version"]
        .as_u64()
        .ok_or(PreferencesError::Malformed)?;
    if version != VERSION {
        return Err(PreferencesError::Version(version));
    }
    // Serde can read structs positionally from arrays too. Require named
    // fields before counting raw entries, including duplicate frequencies.
    if !section["settings"]["direction"].is_string() || !section["mode"].is_string() {
        return Err(PreferencesError::Malformed);
    }
    let groups = section["lockouts"]
        .as_array()
        .ok_or(PreferencesError::Malformed)?;
    check_limits(
        groups
            .iter()
            .map(|g| g["channels_hz"].as_array().map_or(0, Vec::len)),
    )?;
    if groups.iter().any(|g| !g["grid"]["mode"].is_string()) {
        return Err(PreferencesError::Malformed);
    }
    Ok(())
}

pub(super) fn decode(section: &Value) -> Result<RangePreferences, PreferencesError> {
    check_format(section)?;
    let doc = Document::deserialize(section)?;
    let grid = doc.settings.grid()?;
    let mut exclusions = BTreeMap::<GridKey, BTreeSet<u64>>::new();
    for group in doc.lockouts {
        let saved = group.grid.validate()?;
        for hz in group.channels_hz {
            if !saved.contains_hz(hz) {
                return Err(PreferencesError::OffGrid(hz));
            }
            exclusions.entry(group.grid).or_default().insert(hz);
        }
    }
    Ok(RangePreferences {
        grid: Some(grid),
        exclusions,
        original: Some(section.clone()),
        unsaved: std::sync::Arc::default(),
    })
}

fn check_limits(lengths: impl ExactSizeIterator<Item = usize>) -> Result<(), PreferencesError> {
    if lengths.len() > MAX_LOCKED_GRIDS || lengths.sum::<usize>() > MAX_LOCKOUTS {
        return Err(PreferencesError::Limit);
    }
    Ok(())
}

pub(super) fn encode(prefs: &RangePreferences) -> Result<Value, PreferencesError> {
    check_limits(prefs.exclusions.values().map(BTreeSet::len))?;
    let settings = prefs.grid.ok_or(PreferencesError::NoGrid)?.settings();
    let lockouts = prefs
        .exclusions
        .iter()
        .map(|(&grid, channels_hz)| Group {
            grid,
            channels_hz: channels_hz.clone(),
        })
        .collect();
    Ok(serde_json::to_value(Document {
        version: VERSION,
        mode: Mode::Nfm,
        settings,
        lockouts,
    })?)
}
