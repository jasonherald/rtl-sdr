//! Where in its range to tune a window.
//!
//! The receiver has a constant component of its own, which the front end and
//! the detector remove. Both would also remove the carrier of a channel at
//! the very center, and a weak call with little modulation is hardly more
//! than its carrier. So the center keeps out of every passband if the range
//! allows it, and otherwise as far as it can from any channel's carrier.

use super::{ScanCluster, geometry};
use crate::ScannerChannel;
use std::cmp::Reverse;

/// How far to move a center that the detector refuses. In a search over random
/// lists, nine of ten windows that had a good center had one this close.
const SHIFT_HZ: u64 = 250;
const SHIFTS: u64 = 4;

/// The preferred center or the middle of the range if it is free, or else
/// the middle of the free gap closest to the middle of the range.
pub(super) fn choose_center(
    window: &ScanCluster,
    channels: &[ScannerChannel],
    preferred: u64,
) -> u64 {
    let (low, high) = window.center_range_hz.clone().into_inner();
    let middle = u64::midpoint(low, high);
    let mut members: Vec<_> = window
        .channel_indices
        .iter()
        .map(|&i| &channels[i])
        .collect();
    members.sort_unstable_by_key(|channel| channel.frequency_hz());
    [preferred, middle]
        .into_iter()
        .find(|&center| is_free(window, channels, center))
        .or_else(|| nearest(gaps(window, &members), middle))
        .unwrap_or_else(|| furthest_from_carriers(window, &members, middle))
}

/// Free centers close to that of `window`, the nearest first.
pub(super) fn shifted(window: &ScanCluster, channels: &[ScannerChannel]) -> Vec<u64> {
    let center = window.center_hz;
    (1..=SHIFTS)
        .map(|n| n * SHIFT_HZ)
        .flat_map(|by| [center.saturating_sub(by), center.saturating_add(by)])
        .filter(|&center| is_free(window, channels, center))
        .collect()
}

/// Whether the range allows this center, and no passband covers it.
fn is_free(window: &ScanCluster, channels: &[ScannerChannel], center: u64) -> bool {
    window.center_range_hz.contains(&center)
        && window
            .channel_indices
            .iter()
            .map(|&i| &channels[i])
            .all(|ch| center.abs_diff(ch.frequency_hz()) > reach(ch))
}

/// How far from its carrier a passband goes, in whole Hz. The planner's width
/// is rounded up, which is right for what must fit in a window. Here it would
/// cover a free center just outside.
fn reach(channel: &ScannerChannel) -> u64 {
    let half = geometry::width_hz(channel) / 2;
    let outside = 2.0 * f64::from(half) > channel.bandwidth;
    u64::from(half - u32::from(outside))
}

fn nearest(centers: impl IntoIterator<Item = u64>, middle: u64) -> Option<u64> {
    centers.into_iter().min_by_key(|hz| hz.abs_diff(middle))
}

/// The middle of each part of the range that is in no passband.
fn gaps(window: &ScanCluster, members: &[&ScannerChannel]) -> Vec<u64> {
    let mut passbands: Vec<_> = members
        .iter()
        .map(|ch| {
            let (hz, reach) = (ch.frequency_hz(), reach(ch));
            (hz.saturating_sub(reach), hz.saturating_add(reach))
        })
        .collect();
    // A wide one can begin before a narrow one with a lower carrier.
    passbands.sort_unstable();
    let (low, high) = window.center_range_hz.clone().into_inner();
    let mut gaps = Vec::new();
    // The first center that no passband up to here covers.
    let mut from = low;
    for (first, last) in passbands {
        let to = first.min(high.saturating_add(1));
        if from < to {
            gaps.push(u64::midpoint(from, to - 1));
        }
        from = from.max(last.saturating_add(1));
    }
    if from <= high {
        gaps.push(u64::midpoint(from, high));
    }
    gaps
}

/// For `members` in the order of their frequencies. That is halfway between
/// two neighbors, or an end of the range.
fn furthest_from_carriers(window: &ScanCluster, members: &[&ScannerChannel], middle: u64) -> u64 {
    let range = &window.center_range_hz;
    let between = members.windows(2).map(|pair| {
        let (below, above) = (pair[0].frequency_hz(), pair[1].frequency_hz());
        let center = u64::midpoint(below, above);
        (center - below, center)
    });
    let ends = [*range.start(), *range.end()].map(|end| {
        let carriers = members.iter().map(|ch| ch.frequency_hz().abs_diff(end));
        (carriers.min().unwrap_or(0), end)
    });
    between
        .filter(|(_, center)| range.contains(center))
        .chain(ends)
        .max_by_key(|&(distance, center)| (distance, Reverse(center.abs_diff(middle))))
        .map_or(middle, |(_, center)| center)
}

#[cfg(test)]
mod tests {
    use super::super::tests::nfm;
    use super::*;
    use std::ops::RangeInclusive;

    const LOW: u64 = 1_000;

    /// Every whole-Hz center of a small range is tried for comparison.
    #[test]
    fn no_center_is_better_than_the_chosen_one() {
        let lists: [&[(u64, f64)]; 11] = [
            &[(1_200, 200.0)],
            &[(1_200, 500.0)],
            &[(1_100, 300.0), (1_250, 300.0)],
            &[(1_000, 200.0), (1_200, 198.0), (1_400, 200.0)],
            &[(1_000, 199.0), (1_200, 199.0), (1_400, 199.0)],
            &[(900, 250.0), (1_150, 250.0), (1_300, 250.0), (1_550, 260.0)],
            &[(1_200, 900.0), (1_210, 20.0)],
            &[(500, 100.0), (1_200, 100.0), (1_200, 400.0)],
            &[(1_300, 600.0), (1_050, 98.0)],
            // Free, but closer to a carrier than a covered center is: between
            // the two, and above both.
            &[(1_000, 400.0), (1_400, 20.0)],
            &[(1_000, 302.0), (1_300, 298.0)],
        ];
        for list in lists {
            for high in [LOW, 1_001, 1_399, 1_400, 1_450] {
                check(list, LOW..=high);
            }
        }
    }

    /// The one free center is a quarter of a hertz outside both passbands.
    #[test]
    fn a_passband_of_a_fractional_width_covers_no_hertz_beyond_it() {
        let list = [(146_000_000, 12_499.5), (146_020_000, 27_499.5)];
        check(&list, 146_000_000..=146_020_000);
    }

    /// The range ends 600 Hz above the center, and a passband 300 Hz below.
    #[test]
    fn a_center_moves_neither_out_of_its_range_nor_into_a_passband() {
        let channels = [nfm(146_000_000)];
        let edge = 146_000_000 + reach(&channels[0]);
        let window = ScanCluster {
            center_hz: edge + 300,
            center_range_hz: 146_000_000..=edge + 900,
            channel_indices: vec![0],
        };
        let moved = [edge + 50, edge + 550, edge + 800];
        assert_eq!(shifted(&window, &channels), moved);
    }

    fn check(list: &[(u64, f64)], range: RangeInclusive<u64>) {
        let channels: Vec<_> = list
            .iter()
            .map(|&(hz, bandwidth)| ScannerChannel {
                bandwidth,
                ..nfm(hz)
            })
            .collect();
        let window = ScanCluster {
            center_hz: *range.start(),
            center_range_hz: range.clone(),
            channel_indices: (0..channels.len()).collect(),
        };
        let free = |hz: u64| {
            let clear = |&(carrier, bandwidth): &(u64, f64)| {
                f64::from(u32::try_from(hz.abs_diff(carrier)).expect("small")) > bandwidth / 2.0
            };
            list.iter().all(clear)
        };
        let distance = |hz: u64| list.iter().map(|ch| hz.abs_diff(ch.0)).min();
        for preferred in [0, *range.start(), range.start() + 10, *range.end()] {
            let center = choose_center(&window, &channels, preferred);
            assert!(range.contains(&center));
            if range.contains(&preferred) && free(preferred) {
                assert_eq!(center, preferred);
            } else if range.clone().any(free) {
                assert!(free(center), "{list:?} in {range:?}: {center}");
            } else {
                let best = range.clone().map(distance).max();
                assert_eq!(Some(distance(center)), best, "{list:?} in {range:?}");
            }
        }
    }
}
