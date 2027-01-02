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

use super::center::{choose_center, shifted};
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
            if self.may_cut() && !self.settle(&mut window) {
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

    /// Whether the detector accepts the window, if need be with its center
    /// moved a little. Noise comes from whole strips of the spectrum, and
    /// these stay where they are when the channels move. So in a tight window
    /// a small move can free one more strip.
    ///
    /// Only the longest window gets this. At every step of the bisection it
    /// takes several times as long, for hardly fewer windows.
    fn settle(&self, window: &mut ScanCluster) -> bool {
        let chosen = window.center_hz;
        let moved = shifted(window, self.channels);
        for center_hz in std::iter::once(chosen).chain(moved) {
            window.center_hz = center_hz;
            if self.has_references(window) {
                return true;
            }
        }
        window.center_hz = chosen;
        false
    }

    fn has_references(&self, window: &ScanCluster) -> bool {
        let indices = &window.channel_indices;
        let (center_hz, rate) = (window.center_hz, self.rate);
        let checked = ClusterDetector::check_bands(self.channels, indices, center_hz, rate, None);
        !matches!(checked, Err(DetectorError::InsufficientReference { .. }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::candidates;
    use super::super::tests::nfm;
    use super::*;

    const RATE: u32 = 1_024_000;
    /// One strip short at this center, and not 500 Hz below it.
    const TIGHT: u64 = 146_199_071;

    #[test]
    fn a_window_moves_a_little_before_it_is_cut() {
        let wide = ScannerChannel {
            bandwidth: 50_000.0,
            ..nfm(146_000_000)
        };
        let narrow = ScannerChannel {
            bandwidth: 2_500.0,
            ..nfm(146_012_500)
        };
        let channels = [wide, narrow];
        let limits = ClusterLimits {
            capture_rate_hz: RATE,
            edge_guard_hz: RATE / 10,
            vfo_span_hz: RATE,
            min_center_hz: 24_000_000,
            max_center_hz: 1_700_000_000,
        };
        let planner = Planner {
            channels: &channels,
            limits,
            preferred: TIGHT,
            rate: f64::from(RATE),
        };
        let all = candidates(&channels, limits).expect("a valid list");
        let (_, chosen) = planner.first(&all).expect("a window");
        assert_eq!(chosen.center_hz, TIGHT);
        assert!(!planner.has_references(&chosen), "the case itself");

        let windows = planner.windows(&all);
        assert_eq!(windows.len(), 1);
        assert!(planner.has_references(&windows[0]));
    }
}
