//! Satellite recording choices. The existing opt-in switch, decoder
//! availability and elevation checks are always enforced by the recorder.

use std::collections::BTreeMap;

use sdr_config::ConfigManager;
use sdr_sat::ImagingProtocol;
use serde_json::Value;

const PROTOCOLS_KEY: &str = "auto_record_protocols";
const OVERRIDES_KEY: &str = "auto_record_satellite_overrides";

/// Widget order and stable names in the configuration file.
pub(crate) const PROTOCOLS: [(ImagingProtocol, &str); 3] = [
    (ImagingProtocol::Apt, "Apt"),
    (ImagingProtocol::Lrpt, "Lrpt"),
    (ImagingProtocol::Sstv, "Sstv"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecordingFilters {
    pub(crate) protocols: Vec<ImagingProtocol>,
    pub(crate) overrides: BTreeMap<u32, bool>,
}

impl Default for RecordingFilters {
    fn default() -> Self {
        Self {
            protocols: PROTOCOLS.map(|(protocol, _)| protocol).into(),
            overrides: BTreeMap::new(),
        }
    }
}

impl RecordingFilters {
    pub(crate) fn allows(&self, norad_id: u32, protocol: ImagingProtocol) -> bool {
        self.overrides
            .get(&norad_id)
            .copied()
            .unwrap_or_else(|| self.protocols.contains(&protocol))
    }

    pub(crate) fn load(config: &ConfigManager) -> Self {
        config.read(|value| {
            let mut filters = Self::default();
            // An explicit [] keeps only satellites individually included.
            if let Some(list) = value.get(PROTOCOLS_KEY).and_then(Value::as_array) {
                filters.protocols = PROTOCOLS
                    .into_iter()
                    .filter(|(_, name)| list.iter().any(|entry| entry == name))
                    .map(|(protocol, _)| protocol)
                    .collect();
            }
            if let Some(map) = value.get(OVERRIDES_KEY).and_then(Value::as_object) {
                for (key, value) in map {
                    if let Ok(id) = key.parse::<u32>()
                        && id != 0
                        && id.to_string() == *key
                        && let Some(enabled) = value.as_bool()
                    {
                        filters.overrides.insert(id, enabled);
                    }
                }
            }
            filters
        })
    }

    pub(crate) fn save_protocols(&self, config: &ConfigManager) {
        let names: Vec<_> = PROTOCOLS
            .into_iter()
            .filter(|(protocol, _)| self.protocols.contains(protocol))
            .map(|(_, name)| name)
            .collect();
        config.write(|value| value[PROTOCOLS_KEY] = serde_json::json!(names));
    }

    pub(crate) fn save_overrides(&self, config: &ConfigManager) {
        config.write(|value| value[OVERRIDES_KEY] = serde_json::json!(self.overrides));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn missing_recording_filters_preserve_all_protocols() {
        for data in [json!({}), json!({PROTOCOLS_KEY: null, OVERRIDES_KEY: []})] {
            let filters = RecordingFilters::load(&ConfigManager::in_memory(&data));
            for (protocol, _) in PROTOCOLS {
                assert!(filters.allows(1, protocol));
            }
            assert!(filters.overrides.is_empty());
        }
    }

    #[test]
    fn recording_filters_ignore_invalid_entries_and_match_canonical_ids() {
        let config = ConfigManager::in_memory(&json!({
            PROTOCOLS_KEY: ["Apt", "Apt", "unknown", false, "Lrpt"],
            OVERRIDES_KEY: {
                "33591": false, "25544": true, "": false, "0": false, "-1": true,
                "025544": false, "4294967296": true, "57166": "false"
            }
        }));
        let filters = RecordingFilters::load(&config);
        assert_eq!(filters.overrides.len(), 2);
        assert_eq!(
            filters.protocols,
            [ImagingProtocol::Apt, ImagingProtocol::Lrpt]
        );
        assert!(!filters.allows(33_591, ImagingProtocol::Apt));
        assert!(filters.allows(sdr_sat::ISS_NORAD_ID, ImagingProtocol::Sstv));
        assert!(filters.allows(sdr_sat::METEOR_M2_3_NORAD_ID, ImagingProtocol::Lrpt));
    }

    #[test]
    fn recording_filters_persist_empty_selection_and_override_removal() {
        let dir = tempfile::tempdir().expect("test directory");
        let path = dir.path().join("config.json");
        let open = || ConfigManager::load(&path, &json!({})).expect("read config");
        let config = open();
        let mut filters = RecordingFilters::default();
        filters.protocols.clear();
        filters.overrides.insert(sdr_sat::ISS_NORAD_ID, true);
        filters.save_protocols(&config);
        filters.save_overrides(&config);
        config.flush().expect("write config");
        drop(config);
        let config = open();
        assert_eq!(RecordingFilters::load(&config), filters);
        filters.overrides.remove(&sdr_sat::ISS_NORAD_ID);
        filters.save_overrides(&config);
        config.flush().expect("reset config");
        drop(config);
        assert_eq!(RecordingFilters::load(&open()), filters);
    }
}
