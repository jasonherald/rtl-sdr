//! Preflight a complete Range Search before the first tune. Window ownership
//! follows displayed RF, independent of both the waterfall and bookmarks.

use super::{Direction, FrequencyGrid, RangeSettings};
use crate::cluster::{
    ClusterConfig, ClusterDetector, ClusterLimits, ClusterReceiver, DetectorError, ReceiveError,
    ScanCluster, geometry, panel_geometry,
};
use crate::{ChannelKey, ScannerChannel};
use sdr_types::DemodMode;
use std::collections::BTreeSet;

mod fit;

#[cfg(test)]
mod tests;

/// Use the verified source generation, physical tuning limits (inclusive),
/// confirmed complex sample rate and current frontend decimation. A change
/// to any of these invalidates the plan, even with an unchanged VFO span.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReceiverGeometry {
    pub source_id: u64,
    pub min_tuner_hz: u32,
    pub max_tuner_hz: u32,
    pub converter_offset_hz: f64,
    pub capture_rate_hz: u32,
    pub decimation: u32,
}

impl ReceiverGeometry {
    fn effective_rate(self) -> f64 {
        f64::from(self.capture_rate_hz) / f64::from(self.decimation)
    }

    // In every PowerDecimator cascade, the first 1 dB drop occurs
    // beyond 90% of output Nyquist (see the FIR response sweep in tests).
    // Keep whole filters and reference strips inside that common width.
    // Divide last to preserve fractional rates until rounding down in Hz.
    fn vfo_span(self) -> Result<u32, WindowError> {
        if !self.decimation.is_power_of_two() || self.decimation > sdr_dsp::decim_taps::MAX_RATIO {
            return Err(WindowError::InvalidGeometry);
        }
        if self.decimation == 1 {
            return Ok(self.capture_rate_hz);
        }
        let width = u64::from(self.capture_rate_hz) * 9 / (10 * u64::from(self.decimation));
        u32::try_from(width).map_err(|_| WindowError::InvalidGeometry)
    }

    fn limits(self) -> Result<ClusterLimits, WindowError> {
        let (centers, edge_guard_hz) = panel_geometry(
            self.converter_offset_hz,
            f64::from(self.capture_rate_hz),
            self.min_tuner_hz..=self.max_tuner_hz,
        )
        .ok_or(WindowError::InvalidGeometry)?;
        Ok(ClusterLimits {
            capture_rate_hz: self.capture_rate_hz,
            edge_guard_hz,
            vfo_span_hz: self.vfo_span()?,
            min_center_hz: *centers.start(),
            max_center_hz: *centers.end(),
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WindowError {
    #[error("Invalid receiver limits, converter offset, sample rate or decimation")]
    InvalidGeometry,
    #[error("Lockout at {0} Hz is outside the search grid")]
    InvalidLockout(u64),
    #[error("No receiver center covers the full filter at {0} Hz")]
    Unreachable(u64),
    #[error("Cannot monitor {hz} Hz: {source}")]
    Detector { hz: u64, source: DetectorError },
    #[error("Cannot receive {hz} Hz: {source}")]
    Receiver { hz: u64, source: ReceiveError },
    #[error("Search plan changed. Rebuild before accepting samples")]
    Stale,
    #[error("Unknown search window {0}")]
    UnknownWindow(usize),
}

/// A single hardware tune. Only channels listed here belong to this visit,
/// even if its sampled passband overlaps a neighboring window.
#[derive(Debug, PartialEq, Eq)]
pub struct SearchWindow {
    /// Pass this displayed RF to the source, which applies the converter.
    pub center_hz: u64,
    /// Expected physical center after conversion, for diagnostics only.
    pub tuner_hz: u32,
    channels_hz: Vec<u64>,
}

impl SearchWindow {
    /// Eligible displayed frequencies in search order, with lockout holes.
    pub fn channels_hz(&self) -> &[u64] {
        &self.channels_hz
    }
}

/// An immutable, fully checked search. Reuse its visits across sweeps.
/// Only the active visit needs an FFT engine or receive path.
#[derive(Debug)]
pub struct RangePlan {
    grid: FrequencyGrid,
    geometry: ReceiverGeometry,
    locked: BTreeSet<u64>,
    windows: Vec<SearchWindow>,
    usable_span_hz: u32,
}

impl RangePlan {
    /// Prefer the current displayed center when it fits without a DC blind
    /// spot. When every center is locked, return an empty plan so the
    /// controller can report the empty state without tuning.
    pub fn new(
        grid: FrequencyGrid,
        geometry: ReceiverGeometry,
        locked: &BTreeSet<u64>,
        current_center_hz: u64,
    ) -> Result<Self, WindowError> {
        if let Some(&hz) = locked.iter().find(|&&hz| !grid.contains_hz(hz)) {
            return Err(WindowError::InvalidLockout(hz));
        }
        let planner = fit::Planner::new(geometry, grid.settings(), current_center_hz)?;
        let windows = planner.plan(grid, locked)?;
        let plan = Self {
            grid,
            geometry,
            locked: locked.clone(),
            windows,
            usable_span_hz: planner.span,
        };
        // Every visit passed the real detector band planner. All use the
        // same FFT size, IF filter and resampling ratio. Exercise that shared
        // path once here, before a controller can act on any tune.
        if !plan.windows.is_empty() {
            plan.receiver(0, ClusterConfig::default())?;
        }
        Ok(plan)
    }

    /// Check the live snapshot before accepting IQ. Tune confirmation and
    /// settling at the requested window center still belong to the caller.
    pub fn validate(
        &self,
        grid: FrequencyGrid,
        geometry: ReceiverGeometry,
        locked: &BTreeSet<u64>,
    ) -> Result<(), WindowError> {
        if self.grid != grid || self.geometry != geometry || self.locked != *locked {
            return Err(WindowError::Stale);
        }
        Ok(())
    }

    pub fn eligible_count(&self) -> usize {
        self.grid.count() as usize - self.locked.len()
    }

    /// How wide a window can be.
    pub fn span_hz(&self) -> u32 {
        self.usable_span_hz
    }

    pub fn windows(&self) -> &[SearchWindow] {
        &self.windows
    }

    /// The detector and VFO use displayed channel minus displayed center.
    /// Selection indices refer directly to this visit's `channels_hz()`.
    pub fn receiver(
        &self,
        index: usize,
        config: ClusterConfig,
    ) -> Result<ClusterReceiver, WindowError> {
        let visit = self
            .windows
            .get(index)
            .ok_or(WindowError::UnknownWindow(index))?;
        let channels = channels(self.grid.settings(), &visit.channels_hz);
        let center_hz = visit.center_hz;
        let cluster = ScanCluster {
            center_hz,
            center_range_hz: center_hz..=center_hz,
            channel_indices: (0..channels.len()).collect(),
        };
        ClusterReceiver::with_reference_span(
            channels.into(),
            &cluster,
            center_hz,
            self.geometry.effective_rate(),
            config,
            Some(self.usable_span_hz),
        )
        .map_err(|source| WindowError::Receiver {
            hz: visit.channels_hz[0],
            source,
        })
    }
}

// These are temporary DSP settings. No bookmark key is looked up or stored.
fn channels(settings: RangeSettings, frequencies: &[u64]) -> Vec<ScannerChannel> {
    frequencies
        .iter()
        .map(|&frequency_hz| ScannerChannel {
            key: ChannelKey {
                name: String::new(),
                frequency_hz,
            },
            demod_mode: DemodMode::Nfm,
            bandwidth: f64::from(settings.bandwidth_hz),
            ctcss: None,
            voice_squelch: None,
            priority: 0,
            dwell_ms: settings.dwell_ms,
            hang_ms: settings.hang_ms,
        })
        .collect()
}
