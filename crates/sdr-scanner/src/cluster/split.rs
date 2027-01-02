//! Cut a window in two when its channels leave too little free spectrum.
//!
//! The detector compares a channel with the noise beside it. Neighbors that
//! overlap form one busy run, and in the middle of a long run there is no
//! noise nearby. A cut there gives the two sides an end each, and the
//! channels of the other side no longer count as busy.

use super::{ClusterLimits, DetectorError, ReceiveError, ScanCluster};
use crate::ScannerChannel;

/// Two windows for the channels of one that the detector has refused with
/// `error`, or `None` if a cut does not help.
///
/// Every center that fits all channels fits some of them too, so both keep
/// the range of the whole window.
pub(super) fn split(
    window: &ScanCluster,
    channels: &[ScannerChannel],
    limits: ClusterLimits,
    error: &ReceiveError,
) -> Option<[ScanCluster; 2]> {
    let ReceiveError::Detector(DetectorError::InsufficientReference { index }) = error else {
        return None;
    };
    // A caller with one fixed center has asked for one visit.
    if limits.min_center_hz == limits.max_center_hz {
        return None;
    }
    let mut lower = window.channel_indices.clone();
    lower.sort_by_key(|&i| channels[i].frequency_hz());
    let refused = lower.iter().position(|i| i == index)?;
    // The refused channel is the upper end of the lower part. If it is the
    // highest of all, it gets a window of its own.
    let last = lower.len().checked_sub(1)?;
    let upper = lower.split_off((refused + 1).min(last));
    if lower.is_empty() {
        return None;
    }
    Some([lower, upper].map(|mut channel_indices| {
        channel_indices.sort_unstable();
        ScanCluster {
            channel_indices,
            ..window.clone()
        }
    }))
}
