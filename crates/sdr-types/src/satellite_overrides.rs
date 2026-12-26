//! Shared by configuration and pass prediction without a dependency
//! from orbital calculations on the settings store or keyring.

use serde::{Deserialize, Deserializer, Serialize};

/// Optional tuning settings for one NORAD catalog number. Frequency
/// bands and demodulator limits are checked against the satellite.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct SatelliteOverrides {
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub downlink_hz: Option<u64>,
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub bandwidth_hz: Option<u32>,
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub note: Option<String>,
}

// An invalid field must not discard its valid siblings or other satellites.
fn optional<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Field<T> {
        Value(T),
        Invalid(serde::de::IgnoredAny),
    }
    Ok(match Field::deserialize(d)? {
        Field::Value(value) => Some(value),
        Field::Invalid(_) => None,
    })
}
