//! Resolve manual tuning once, leaving orbital data and the built-in
//! catalog intact. Only an explicit, valid field activates a badge.

use crate::{HAM_UHF_70CM_BAND_HZ, HAM_VHF_2M_BAND_HZ, KNOWN_SATELLITES, KnownSatellite};
use sdr_types::{
    DemodMode, LSB_MAX_BANDWIDTH, LSB_MIN_BANDWIDTH, NFM_MAX_BANDWIDTH, NFM_MIN_BANDWIDTH,
    SatelliteOverrides,
};
use std::collections::BTreeMap;

impl KnownSatellite {
    /// Apply valid tuning fields independently. Orbital identity, receive
    /// mode, protocol and the LRPT decoder profile never change.
    #[must_use]
    pub fn with_overrides(&self, settings: &SatelliteOverrides) -> Self {
        self.checked_override(settings).unwrap_or(*self)
    }

    // Return Some even if a valid pin currently matches the default, so
    // the operator can still see which values will persist across upgrades.
    fn checked_override(&self, settings: &SatelliteOverrides) -> Option<Self> {
        let bands = self.imaging_protocol.map_or(
            &[HAM_VHF_2M_BAND_HZ, HAM_UHF_70CM_BAND_HZ][..],
            |protocol| protocol.allowed_bands_hz(),
        );
        let downlink_hz = settings
            .downlink_hz
            .filter(|hz| bands.iter().any(|&(low, high)| (low..=high).contains(hz)));
        let bandwidth_hz = settings.bandwidth_hz.filter(|&hz| {
            let hz = f64::from(hz);
            match self.demod_mode {
                DemodMode::Nfm => (NFM_MIN_BANDWIDTH..=NFM_MAX_BANDWIDTH).contains(&hz),
                DemodMode::Lsb => (LSB_MIN_BANDWIDTH..=LSB_MAX_BANDWIDTH).contains(&hz),
                // LRPT has a fixed IF bandwidth. Future modes must explicitly
                // opt into user-adjustable bandwidth.
                _ => false,
            }
        });
        (downlink_hz.is_some() || bandwidth_hz.is_some()).then_some(Self {
            downlink_hz: downlink_hz.unwrap_or(self.downlink_hz),
            bandwidth_hz: bandwidth_hz.unwrap_or(self.bandwidth_hz),
            ..*self
        })
    }
}

/// Session tuning for known satellites, keyed by NORAD ID. An empty
/// catalog of overrides gives the compiled tuning for every lookup.
#[derive(Debug, Clone, Default)]
pub struct SatelliteCatalog(BTreeMap<u32, KnownSatellite>);

impl SatelliteCatalog {
    #[must_use]
    pub fn new(settings: &BTreeMap<u32, SatelliteOverrides>) -> Self {
        let mut catalog = Self::default();
        for known in KNOWN_SATELLITES {
            if let Some(fields) = settings.get(&known.norad_id)
                && let Some(resolved) = known.checked_override(fields)
            {
                catalog.0.insert(known.norad_id, resolved);
            }
        }
        catalog
    }

    /// Effective settings for a built-in catalog entry.
    #[must_use]
    pub fn resolve(&self, known: &KnownSatellite) -> KnownSatellite {
        self.0.get(&known.norad_id).copied().unwrap_or(*known)
    }

    #[must_use]
    pub fn is_overridden(&self, norad_id: u32) -> bool {
        self.0.contains_key(&norad_id)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{
        AO_7_NORAD_ID, ISS_NORAD_ID, ISS_SSTV_BANDWIDTH_HZ, ISS_SSTV_DOWNLINK_HZ,
        METEOR_M2_3_NORAD_ID,
    };

    fn known(id: u32) -> KnownSatellite {
        *KNOWN_SATELLITES.iter().find(|s| s.norad_id == id).unwrap()
    }

    #[test]
    fn satellite_overrides_keep_defaults_for_invalid_values_and_notes() {
        for downlink in [0, 145_800, 137_900_000, u64::MAX] {
            let map = BTreeMap::from([(
                ISS_NORAD_ID,
                SatelliteOverrides {
                    downlink_hz: Some(downlink),
                    bandwidth_hz: Some(u32::MAX),
                    note: None,
                },
            )]);
            let catalog = SatelliteCatalog::new(&map);
            assert!(!catalog.is_overridden(ISS_NORAD_ID));
            let sat = catalog.resolve(&known(ISS_NORAD_ID));
            assert_eq!(sat.downlink_hz, ISS_SSTV_DOWNLINK_HZ);
            assert_eq!(sat.bandwidth_hz, ISS_SSTV_BANDWIDTH_HZ);
        }
        let note = SatelliteOverrides {
            note: Some("ARISS".into()),
            ..Default::default()
        };
        let catalog = SatelliteCatalog::new(&BTreeMap::from([(ISS_NORAD_ID, note)]));
        assert!(!catalog.is_overridden(ISS_NORAD_ID));
    }

    #[test]
    fn satellite_overrides_show_valid_pins_and_skip_locked_bandwidth() {
        let settings = BTreeMap::from([
            (
                ISS_NORAD_ID,
                SatelliteOverrides {
                    bandwidth_hz: Some(ISS_SSTV_BANDWIDTH_HZ),
                    ..Default::default()
                },
            ),
            (
                METEOR_M2_3_NORAD_ID,
                SatelliteOverrides {
                    bandwidth_hz: Some(known(METEOR_M2_3_NORAD_ID).bandwidth_hz),
                    ..Default::default()
                },
            ),
        ]);
        let catalog = SatelliteCatalog::new(&settings);
        assert!(catalog.is_overridden(ISS_NORAD_ID));
        assert!(!catalog.is_overridden(METEOR_M2_3_NORAD_ID));
    }

    #[test]
    fn satellite_overrides_respect_demodulator_and_protocol_limits() {
        let mut settings = SatelliteOverrides {
            downlink_hz: Some(137_100_000),
            bandwidth_hz: Some(38_000),
            note: None,
        };
        let meteor = known(METEOR_M2_3_NORAD_ID);
        let sat = meteor.with_overrides(&settings);
        assert_eq!(sat.downlink_hz, 137_100_000);
        assert_eq!(sat.bandwidth_hz, meteor.bandwidth_hz);
        let iss = known(ISS_NORAD_ID).with_overrides(&settings);
        assert_eq!(iss.downlink_hz, ISS_SSTV_DOWNLINK_HZ);
        assert_eq!(iss.bandwidth_hz, 38_000);
        let ao = known(AO_7_NORAD_ID);
        assert_eq!(ao.with_overrides(&settings).bandwidth_hz, ao.bandwidth_hz);
        settings.bandwidth_hz = Some(500);
        assert_eq!(ao.with_overrides(&settings).bandwidth_hz, 500);
        settings.downlink_hz = Some(145_800_001);
        for invalid in [0, 999, 50_001] {
            settings.bandwidth_hz = Some(invalid);
            let iss = known(ISS_NORAD_ID).with_overrides(&settings);
            assert_eq!(iss.downlink_hz, 145_800_001);
            assert_eq!(iss.bandwidth_hz, ISS_SSTV_BANDWIDTH_HZ);
        }
    }
}
