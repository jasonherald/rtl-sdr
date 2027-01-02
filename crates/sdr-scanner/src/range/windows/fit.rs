//! Grow one window at a time. Equal-width passbands arrive in ascending
//! order, so the first supplies the upper tuner limit and the last the lower.

use super::{
    BTreeSet, ClusterDetector, ClusterLimits, DetectorError, Direction, FrequencyGrid,
    RangeSettings, ReceiverGeometry, ScannerChannel, SearchWindow, WindowError, channels, geometry,
};
use std::cmp::Reverse;
use std::ops::RangeInclusive;

pub(super) struct Planner {
    limits: ClusterLimits,
    pub(super) span: u32,
    geometry: ReceiverGeometry,
    settings: RangeSettings,
    current: u64,
}

impl Planner {
    pub(super) fn new(
        geometry: ReceiverGeometry,
        settings: RangeSettings,
        current: u64,
    ) -> Result<Self, WindowError> {
        let limits = geometry.limits()?;
        let span = geometry::usable_span(limits).map_err(|_| WindowError::InvalidGeometry)?;
        Ok(Self {
            limits,
            span,
            geometry,
            settings,
            current,
        })
    }

    fn centers(&self, hz: u64) -> Result<RangeInclusive<u64>, WindowError> {
        geometry::nfm_centers(hz, self.settings.bandwidth_hz, self.limits, self.span)
            .ok_or(WindowError::Unreachable(hz))
    }

    pub(super) fn plan(
        &self,
        grid: FrequencyGrid,
        locked: &BTreeSet<u64>,
    ) -> Result<Vec<SearchWindow>, WindowError> {
        // Partition from the same end for Up and Down. Reversing only
        // traversal keeps all window seams and physical tunes identical.
        let down = self.settings.direction == Direction::Down;
        let mut iter = grid.centers();
        let ascending = std::iter::from_fn(|| if down { iter.next_back() } else { iter.next() });
        let mut windows = Vec::new();
        let mut pending = Vec::new();
        for hz in ascending.filter(|hz| !locked.contains(hz)) {
            let low = *self.centers(hz)?.start();
            while let Some(&first) = pending.first() {
                if low <= *self.centers(first)?.end() {
                    break;
                }
                windows.push(self.take_window(&mut pending)?);
            }
            pending.push(hz);
        }
        while !pending.is_empty() {
            windows.push(self.take_window(&mut pending)?);
        }
        if down {
            windows.reverse();
        }
        Ok(windows)
    }

    fn take_window(&self, pending: &mut Vec<u64>) -> Result<SearchWindow, WindowError> {
        let members = channels(self.settings, pending);
        let indices: Vec<_> = (0..members.len()).collect();
        let high = *self.centers(pending[0])?.end();
        // A full window can run out of noise references after decimation
        // or near an isolated unlocked channel. Try it first, then bisect
        // the prefix length instead of rebuilding thousands of nearly
        // identical band plans. Strip alignment can change feasibility, so
        // keep only a tested fit and do not assume a minimum window count.
        let mut n = members.len();
        let (mut fits, mut rejected) = (0, n + 1);
        let mut chosen = None;
        while rejected - fits > 1 {
            let low = *self.centers(pending[n - 1])?.start();
            if let Some(center) =
                self.find_center(&pending[..n], &members[..n], &indices[..n], low..=high)?
            {
                fits = n;
                chosen = Some(center);
            } else {
                rejected = n;
            }
            n = usize::midpoint(fits, rejected);
        }
        let center_hz = chosen.ok_or(WindowError::Detector {
            hz: pending[0],
            source: DetectorError::InsufficientReference { index: 0 },
        })?;
        let mut channels_hz: Vec<_> = pending.drain(..fits).collect();
        if self.settings.direction == Direction::Down {
            channels_hz.reverse();
        }
        Ok(SearchWindow {
            center_hz,
            tuner_hz: self.tuner_hz(center_hz)?,
            channels_hz,
        })
    }

    fn find_center(
        &self,
        frequencies: &[u64],
        members: &[ScannerChannel],
        indices: &[usize],
        range: RangeInclusive<u64>,
    ) -> Result<Option<u64>, WindowError> {
        let choices = candidates(
            frequencies,
            self.settings.bandwidth_hz,
            range.clone(),
            self.current,
        );
        // A singleton cannot be split. In a tight span, one whole-Hz
        // shift can expose another complete noise strip. Exhaust the
        // remaining legal centers before declaring it impossible.
        let remaining = (members.len() == 1).then_some(range).into_iter().flatten();
        for center_hz in choices.into_iter().chain(remaining) {
            match ClusterDetector::check_bands(
                members,
                indices,
                center_hz,
                self.geometry.effective_rate(),
                Some(self.span),
            ) {
                Ok(()) => return Ok(Some(center_hz)),
                Err(DetectorError::InsufficientReference { .. }) => (),
                Err(source) => {
                    return Err(WindowError::Detector {
                        hz: frequencies[0],
                        source,
                    });
                }
            }
        }
        Ok(None)
    }

    // Panel limits bound both coordinates to exact integer Hz.
    #[allow(clippy::cast_possible_truncation)]
    fn tuner_hz(&self, center_hz: u64) -> Result<u32, WindowError> {
        let center = u32::try_from(center_hz).map_err(|_| WindowError::InvalidGeometry)?;
        u32::try_from(i64::from(center) + self.geometry.converter_offset_hz as i64)
            .map_err(|_| WindowError::InvalidGeometry)
    }
}

// Try the current tune first when safe. If the midpoint falls inside a
// passband, try its nearest edges, clipped to the feasible center range.
// The outer limits also give a narrow window room for one-sided references.
fn candidates(
    frequencies: &[u64],
    width: u32,
    range: RangeInclusive<u64>,
    current: u64,
) -> Vec<u64> {
    let (low, high) = range.into_inner();
    let mid = u64::midpoint(low, high);
    let radius = u64::from(width.div_ceil(2));
    let nearest = |center: u64| {
        *frequencies
            .iter()
            .min_by_key(|hz| hz.abs_diff(center))
            .expect("nonempty window")
    };
    let channel = nearest(mid);
    let mut choices = vec![
        mid,
        channel.saturating_sub(radius).clamp(low, high),
        channel.saturating_add(radius).clamp(low, high),
        low,
        high,
        current.clamp(low, high),
    ];
    choices.sort_unstable_by_key(|&hz| {
        let clearance = nearest(hz).abs_diff(hz).min(radius);
        (Reverse(clearance), hz != current, hz.abs_diff(mid), hz)
    });
    choices.dedup();
    choices
}
