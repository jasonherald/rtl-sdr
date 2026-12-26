//! Manual, per-NORAD satellite settings.

use crate::{ConfigManager, SatelliteOverrides};
use std::collections::BTreeMap;

impl ConfigManager {
    /// Read the optional map without touching any other setting or
    /// rewriting user notes. Only canonical decimal NORAD keys count.
    #[must_use]
    pub fn satellite_overrides(&self) -> BTreeMap<u32, SatelliteOverrides> {
        self.read(|root| {
            let Some(map) = root
                .get("satellite_overrides")
                .and_then(serde_json::Value::as_object)
            else {
                return BTreeMap::new();
            };
            map.iter()
                .filter_map(|(key, value)| {
                    let id = key.parse::<u32>().ok()?;
                    if id == 0 || key != &id.to_string() || !value.is_object() {
                        return None;
                    }
                    Some((id, serde_json::from_value(value.clone()).ok()?))
                })
                .collect()
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn satellite_overrides_round_trip_partial_values_and_note() {
        let map = json!({
            "25544": {"downlink_hz":145_800_000,"bandwidth_hz":38_000,"note":"ARISS"},
            "57166": {"downlink_hz":137_100_000},
            "7530": {"bandwidth_hz":3000}
        });
        let cfg = ConfigManager::in_memory(&json!({"satellite_overrides": map}));
        assert_eq!(
            serde_json::to_value(cfg.satellite_overrides()).unwrap(),
            map
        );
    }

    #[test]
    fn satellite_overrides_ignore_invalid_keys_and_fields_independently() {
        let cfg = ConfigManager::in_memory(&json!({"satellite_overrides":{
            "025544": {"bandwidth_hz": 25_000},
            "bad": {}, "99": [], "0": {}, "777": "wrong type",
            "25544": {"downlink_hz": -1, "bandwidth_hz":38_000, "note":{}},
            "57166": {"downlink_hz":137_100_000, "bandwidth_hz":4_294_967_296_u64},
            "7530": {"downlink_hz":"145.8", "bandwidth_hz":3000.5}
        }}));
        let values = cfg.satellite_overrides();
        assert_eq!(values.len(), 3);
        assert_eq!(values[&25_544].bandwidth_hz, Some(38_000));
        assert_eq!(values[&25_544].downlink_hz, None);
        assert_eq!(values[&57_166].downlink_hz, Some(137_100_000));
        assert_eq!(values[&57_166].bandwidth_hz, None);
        assert_eq!(values[&7530], SatelliteOverrides::default());
    }
}
