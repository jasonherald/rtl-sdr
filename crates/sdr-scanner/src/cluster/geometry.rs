//! Fit complete NFM passbands inside both the guarded capture and the VFO span.

use super::{ClusterLimits, ClusterPlanError};
use crate::ScannerChannel;
use sdr_types::{DemodMode, NFM_MAX_BANDWIDTH, NFM_MIN_BANDWIDTH};
use std::ops::RangeInclusive;

pub(super) fn usable_span(limits: ClusterLimits) -> Result<u32, ClusterPlanError> {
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

    // 2 * |offset| + bandwidth <= span. Only bandwidth can be fractional,
    // so rounding it up before integer subtraction preserves every legal Hz.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the validated NFM bandwidth rounds up to at most 50,000 Hz"
    )]
    let width = channel.bandwidth.ceil() as u32;
    let remaining = span_hz
        .checked_sub(width)
        .ok_or(ClusterPlanError::Unreachable { index })?;
    let offset = u64::from(remaining / 2);
    let frequency = channel.frequency_hz();
    let low = frequency.saturating_sub(offset).max(limits.min_center_hz);
    let high = frequency.saturating_add(offset).min(limits.max_center_hz);
    if low > high {
        return Err(ClusterPlanError::Unreachable { index });
    }
    Ok(low..=high)
}
