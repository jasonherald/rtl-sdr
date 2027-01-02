//! Plan NFM scan windows, detect activity and verify one channel at a time (#888).
//!
//! A visible signal must also be reachable by the audio path. For example,
//! the display FFT sees the raw sample rate while the VFO may receive
//! decimated samples. Supply the limits of the path that will actually run.

use crate::ScannerChannel;
use std::ops::RangeInclusive;

mod center;
mod change;
mod detector;
pub(crate) mod geometry;
mod receiver;
mod rotation;
mod selection;
mod split;

pub use change::{PathChange, PathState};
pub use detector::{ChannelActivity, ClusterDetector, DetectorError};
pub use geometry::panel_geometry;
pub use receiver::{
    AutoStart, ClusterBlock, ClusterConfig, ClusterReceiver, ClusterSquelch, ReceiveError,
};
pub use rotation::{ClusterRotation, RotationError};
pub use selection::{ClusterSelector, GateReport, Selection, SelectionError};

/// One snapshot of the receiver's constraints. The legal centers must be
/// a contiguous range in bookmark RF coordinates after converter correction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClusterLimits {
    /// Confirmed complex sample rate, in samples per second.
    pub capture_rate_hz: u32,
    /// Unusable capture bandwidth at *each* edge, in Hz.
    pub edge_guard_hz: u32,
    /// Full usable width at the VFO offset mixer after decimation and filter
    /// margins. Round a fractional span down. This can be much wider than
    /// the NFM demodulator's IF rate.
    pub vfo_span_hz: u32,
    /// Lowest legal tuner center. Use equal bounds for a fixed capture.
    pub min_center_hz: u64,
    /// Highest legal tuner center, inclusive.
    pub max_center_hz: u64,
}

/// A set of bookmarks that can share a single hardware tune.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanCluster {
    /// Suggested center halfway across the feasible range, rounded down.
    pub center_hz: u64,
    /// All integer centers that fit every member's complete passband.
    /// This lets a controller keep an existing tune or avoid a DC spur.
    pub center_range_hz: RangeInclusive<u64>,
    /// Indices into the input snapshot in bookmark order. Entries sharing
    /// a frequency retain their independent tone, priority and hang rules.
    pub channel_indices: Vec<usize>,
}

/// Why the caller must fall back to sequential scanning or revise the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ClusterPlanError {
    #[error("Receiver limits leave no usable scan window")]
    InvalidLimits,
    #[error("Scanner entry {index} requires a mode other than NFM")]
    UnsupportedMode { index: usize },
    #[error("Scanner entry {index} has an invalid NFM bandwidth")]
    InvalidBandwidth { index: usize },
    #[error("No allowed receiver center covers scanner entry {index}")]
    Unreachable { index: usize },
}

/// Cover the eligible bookmarks with the fewest windows, ordered by center.
///
/// Pass the current scan-enabled, unlocked snapshot. Replan when its order,
/// membership, tuning or receiver limits change. Empty input with valid
/// limits returns no windows. Time is O(n log n) and extra space is O(n).
///
/// # Errors
///
/// Invalid limits or the first unsupported or unreachable entry in input
/// order fail the whole plan. The caller can explain the fallback without
/// quietly dropping bookmarks.
pub fn plan_clusters(
    channels: &[ScannerChannel],
    limits: ClusterLimits,
) -> Result<Vec<ScanCluster>, ClusterPlanError> {
    let candidates = candidates(channels, limits)?;
    let mut rest = candidates.as_slice();
    let mut clusters = Vec::new();
    while let Some((count, cluster)) = leading(rest) {
        clusters.push(cluster);
        rest = &rest[count..];
    }
    Ok(clusters)
}

/// An entry of the list, with the centers that can receive it.
type Candidate = (usize, RangeInclusive<u64>);

/// Sorted by the first center, since passband widths can differ.
fn candidates(
    channels: &[ScannerChannel],
    limits: ClusterLimits,
) -> Result<Vec<Candidate>, ClusterPlanError> {
    let span = geometry::usable_span(limits)?;
    let mut candidates = Vec::with_capacity(channels.len());
    for (index, channel) in channels.iter().enumerate() {
        let range = geometry::centers(channel, index, limits, span)?;
        candidates.push((index, range));
    }
    candidates.sort_unstable_by_key(|(_, range)| (*range.start(), *range.end()));
    Ok(candidates)
}

/// The window with as many of the first candidates as fit, and their number.
///
/// When the next interval starts beyond the common upper bound, the member
/// that set that bound cannot share a tune with any later entry. Each group
/// therefore requires a distinct tune even in an optimal plan.
fn leading(candidates: &[Candidate]) -> Option<(usize, ScanCluster)> {
    let (_, range) = candidates.first()?;
    let (mut low, mut high) = range.clone().into_inner();
    let mut indices = Vec::new();
    for (index, next) in candidates {
        if *next.start() > high {
            break;
        }
        low = *next.start();
        high = high.min(*next.end());
        indices.push(*index);
    }
    indices.sort_unstable();
    Some((
        indices.len(),
        ScanCluster {
            center_hz: u64::midpoint(low, high),
            center_range_hz: low..=high,
            channel_indices: indices,
        },
    ))
}

#[cfg(test)]
mod tests;
