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

/// The preferred center or the middle of the range if it is free, or else
/// the middle of the free gap closest to the middle of the range.
pub(super) fn choose_center(
    window: &ScanCluster,
    channels: &[ScannerChannel],
    preferred: u64,
) -> u64 {
    let range = &window.center_range_hz;
    let middle = u64::midpoint(*range.start(), *range.end());
    let mut members: Vec<_> = window
        .channel_indices
        .iter()
        .map(|&i| &channels[i])
        .collect();
    members.sort_unstable_by_key(|channel| channel.frequency_hz());
    let free = |center: &u64| {
        range.contains(center)
            && members
                .iter()
                .all(|ch| center.abs_diff(ch.frequency_hz()) > reach(ch))
    };
    [preferred, middle]
        .into_iter()
        .find(free)
        .or_else(|| nearest(gaps(window, &members), middle))
        .unwrap_or_else(|| furthest_from_carriers(window, &members, middle))
}

/// How far from its carrier a passband goes, in whole Hz.
fn reach(channel: &ScannerChannel) -> u64 {
    u64::from(geometry::width_hz(channel) / 2)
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
                check(list, high);
            }
        }
    }

    fn check(list: &[(u64, f64)], high: u64) {
        let channels: Vec<_> = list
            .iter()
            .map(|&(hz, bandwidth)| ScannerChannel {
                bandwidth,
                ..nfm(hz)
            })
            .collect();
        let window = ScanCluster {
            center_hz: LOW,
            center_range_hz: LOW..=high,
            channel_indices: (0..channels.len()).collect(),
        };
        let free = |hz: u64| {
            let clear = |&(carrier, bandwidth): &(u64, f64)| {
                f64::from(u32::try_from(hz.abs_diff(carrier)).expect("small")) > bandwidth / 2.0
            };
            list.iter().all(clear)
        };
        let distance = |hz: u64| list.iter().map(|ch| hz.abs_diff(ch.0)).min();
        for preferred in [0, LOW, 1_010, high] {
            let center = choose_center(&window, &channels, preferred);
            assert!((LOW..=high).contains(&center));
            if (LOW..=high).contains(&preferred) && free(preferred) {
                assert_eq!(center, preferred);
            } else if (LOW..=high).any(free) {
                assert!(free(center), "{list:?} to {high}: {center}");
            } else {
                let best = (LOW..=high).map(distance).max();
                assert_eq!(Some(distance(center)), best, "{list:?} to {high}");
            }
        }
    }
}
