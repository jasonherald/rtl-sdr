//! Fit complete NFM passbands inside both the guarded capture and the VFO span.

use super::{ClusterLimits, ClusterPlanError};
use crate::ScannerChannel;
use sdr_types::{DemodMode, NFM_MAX_BANDWIDTH, NFM_MIN_BANDWIDTH};
use std::ops::RangeInclusive;

const PANEL_MIN_HZ: u32 = 24_000_000;
const PANEL_MAX_HZ: u32 = 1_700_000_000;
const EDGE_GUARD_FRACTION: f64 = 0.1;

/// Displayed centers and per-edge guard shared by both scanner panel modes.
/// The physical tuner may narrow the conservative panel range, never widen
/// it. The source applies the converter when committing a displayed tune.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn panel_geometry(
    offset: f64,
    capture_rate: f64,
    tuner_hz: RangeInclusive<u32>,
) -> Option<(RangeInclusive<u64>, u32)> {
    let low = (f64::from(PANEL_MIN_HZ.max(*tuner_hz.start())) - offset).max(0.0);
    let high = f64::from(PANEL_MAX_HZ.min(*tuner_hz.end())) - offset;
    if !offset.is_finite()
        || offset.abs() > f64::from(u32::MAX)
        || offset.fract() != 0.0
        || high < low
        || high > f64::from(u32::MAX)
        || !capture_rate.is_finite()
        || capture_rate <= 0.0
    {
        return None;
    }
    let guard = (capture_rate * EDGE_GUARD_FRACTION).ceil() as u32;
    Some((low as u64..=high as u64, guard))
}

pub(crate) fn usable_span(limits: ClusterLimits) -> Result<u32, ClusterPlanError> {
    if limits.min_center_hz > limits.max_center_hz {
        return Err(ClusterPlanError::InvalidLimits);
    }
    limits
        .edge_guard_hz
        .checked_mul(2)
        .and_then(|guards| limits.capture_rate_hz.checked_sub(guards))
        .map(|guarded| guarded.min(limits.vfo_span_hz))
        .filter(|&span| span > 0)
        .ok_or(ClusterPlanError::InvalidLimits)
}

/// Return all legal whole-Hz tuner centers that can receive this channel.
pub(super) fn centers(
    channel: &ScannerChannel,
    index: usize,
    limits: ClusterLimits,
    span_hz: u32,
) -> Result<RangeInclusive<u64>, ClusterPlanError> {
    if channel.demod_mode != DemodMode::Nfm {
        return Err(ClusterPlanError::UnsupportedMode { index });
    }
    if !(NFM_MIN_BANDWIDTH..=NFM_MAX_BANDWIDTH).contains(&channel.bandwidth) {
        return Err(ClusterPlanError::InvalidBandwidth { index });
    }

    let width = width_hz(channel);
    nfm_centers(channel.frequency_hz(), width, limits, span_hz)
        .ok_or(ClusterPlanError::Unreachable { index })
}

// 2 * |offset| + bandwidth <= span. Only bandwidth can be fractional,
// so rounding it up before integer subtraction preserves every legal Hz.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the validated NFM bandwidth rounds up to at most 50,000 Hz"
)]
pub(super) fn width_hz(channel: &ScannerChannel) -> u32 {
    channel.bandwidth.ceil() as u32
}

// Uniform Range Search grids already have integral, validated NFM widths.
pub(crate) fn nfm_centers(
    frequency: u64,
    width: u32,
    limits: ClusterLimits,
    span_hz: u32,
) -> Option<RangeInclusive<u64>> {
    let offset = u64::from(span_hz.checked_sub(width)? / 2);
    let low = frequency.saturating_sub(offset).max(limits.min_center_hz);
    let high = frequency.saturating_add(offset).min(limits.max_center_hz);
    (low <= high).then_some(low..=high)
}
