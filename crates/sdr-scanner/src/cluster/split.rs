//! Windows that fit the receiver and also leave the detector enough free
//! spectrum.
//!
//! The detector compares a channel with the noise beside it. Neighbors that
//! overlap form one busy run, and in the middle of a long run there is no
//! noise nearby. Such a run is cut: each part has ends, and the channels of
//! the other part no longer count as busy.
//!
//! That is also the price of a cut. While several channels just beyond it
//! transmit, a channel near the cut is compared with them instead of noise,
//! and a weak call on it can be missed. The same holds for the channels just
//! outside any window. They cannot be kept out of the comparison, as then
//! the cut would gain nothing. One call usually does little harm, since the
//! detector takes the median.

use super::center::choose_center;
use super::{Candidate, ClusterDetector, ClusterLimits, DetectorError, ScanCluster, leading};
use crate::ScannerChannel;

pub(super) struct Planner<'a> {
    pub channels: &'a [ScannerChannel],
    pub limits: ClusterLimits,
    /// The center to keep if a window allows it.
    pub preferred: u64,
    pub rate: f64,
}

impl Planner<'_> {
    /// Take as many channels as possible into each window, from the lowest
    /// one on. A window that the detector refuses for another reason, or
    /// with a single channel, is left for the receiver to report.
    ///
    /// That makes the fewest windows if every part of a window that the
    /// detector accepts is accepted too. It is so for a plain run of
    /// channels, but not in general: a narrow filter changes the FFT for
    /// its whole window.
    pub(super) fn windows(&self, mut rest: &[Candidate]) -> Vec<ScanCluster> {
        let mut windows = Vec::new();
        while let Some((mut count, mut window)) = self.first(rest) {
            if self.may_cut() && !self.has_references(&window) {
                (count, window) = self.longest(rest, window, count);
            }
            windows.push(window);
            rest = &rest[count..];
        }
        windows
    }

    /// A caller with one fixed center has asked for one visit.
    fn may_cut(&self) -> bool {
        self.limits.min_center_hz != self.limits.max_center_hz
    }

    fn first(&self, rest: &[Candidate]) -> Option<(usize, ScanCluster)> {
        let (count, mut window) = leading(rest)?;
        window.center_hz = choose_center(&window, self.channels, self.preferred);
        Some((count, window))
    }

    /// Bisect between one channel and the `refused` first ones. Each step
    /// looks at the whole spectrum once, so a long list needs few of them.
    fn longest(
        &self,
        rest: &[Candidate],
        window: ScanCluster,
        mut refused: usize,
    ) -> (usize, ScanCluster) {
        let mut accepted = (refused, window);
        let mut count = 1;
        if let Some(single) = self.first(&rest[..1]) {
            accepted = single;
        }
        while count + 1 < refused {
            let middle = usize::midpoint(count, refused);
            match self.first(&rest[..middle]) {
                Some(longer) if self.has_references(&longer.1) => {
                    accepted = longer;
                    count = middle;
                }
                _ => refused = middle,
            }
        }
        accepted
    }

    fn has_references(&self, window: &ScanCluster) -> bool {
        let indices = &window.channel_indices;
        let (center_hz, rate) = (window.center_hz, self.rate);
        let checked = ClusterDetector::check_bands(self.channels, indices, center_hz, rate, None);
        !matches!(checked, Err(DetectorError::InsufficientReference { .. }))
    }
}
