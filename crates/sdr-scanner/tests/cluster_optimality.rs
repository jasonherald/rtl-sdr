//! Independent oracle for #888. Five legal tuner centers make it cheap
//! to try every subset of centers, regardless of how the planner groups.

use sdr_scanner::cluster::{ClusterLimits, plan_clusters};
use sdr_scanner::{ChannelKey, DEFAULT_DWELL_MS, DEFAULT_HANG_MS, ScannerChannel};
use sdr_types::DemodMode;

const BASE: u64 = 146_000_000;
const CENTERS: u32 = 5;
const LIMITS: ClusterLimits = ClusterLimits {
    capture_rate_hz: 16_000,
    edge_guard_hz: 1_748,
    vfo_span_hz: 15_000,
    min_center_hz: BASE,
    max_center_hz: BASE + 4,
};

// The guarded span is 12,504 Hz. These widths allow offsets of up to
// two, one or zero integer Hz, including a fractional passband edge.
const WIDTHS: [f64; 3] = [12_500.0, 12_501.5, 12_504.0];

fn channel(index: usize, choice: usize) -> ScannerChannel {
    ScannerChannel {
        key: ChannelKey {
            name: format!("bookmark {index}"),
            frequency_hz: BASE + (choice / WIDTHS.len()) as u64,
        },
        demod_mode: DemodMode::Nfm,
        bandwidth: WIDTHS[choice % WIDTHS.len()],
        ctcss: None,
        voice_squelch: None,
        priority: 0,
        dwell_ms: DEFAULT_DWELL_MS,
        hang_ms: DEFAULT_HANG_MS,
    }
}

fn legal_centers(channel: &ScannerChannel) -> u32 {
    let mut mask = 0;
    for offset in 0..CENTERS {
        let distance = channel.frequency_hz().abs_diff(BASE + u64::from(offset));
        let distance = f64::from(u32::try_from(distance).expect("small lattice"));
        if distance + channel.bandwidth / 2.0 <= 6_252.0 {
            mask |= 1 << offset;
        }
    }
    mask
}

fn check_plan(channels: &[ScannerChannel; 4]) {
    let masks = channels.each_ref().map(legal_centers);
    let minimum = (1_u32..1 << CENTERS)
        .filter(|set| masks.iter().all(|mask| set & mask != 0))
        .map(u32::count_ones)
        .min()
        .expect("every channel fits at its own center");
    let plan = plan_clusters(channels, LIMITS).expect("feasible channels");
    assert_eq!(plan.len(), minimum as usize, "{channels:?}");

    let mut assigned = Vec::new();
    for cluster in plan {
        assert!(cluster.channel_indices.is_sorted());
        let common = cluster
            .channel_indices
            .iter()
            .map(|&i| masks[i])
            .reduce(|a, b| a & b)
            .expect("every cluster must contain at least one bookmark");
        assert_ne!(common, 0, "{channels:?}");
        let first = BASE + u64::from(common.trailing_zeros());
        let last = BASE + u64::from(common.ilog2());
        assert_eq!(cluster.center_range_hz, first..=last);
        assert!(cluster.center_range_hz.contains(&cluster.center_hz));
        assigned.extend(cluster.channel_indices);
    }
    assigned.sort_unstable();
    assert_eq!(assigned, [0, 1, 2, 3], "{channels:?}");
}

#[test]
fn every_ordered_four_bookmark_list_uses_the_fewest_feasible_tunes() {
    // 15^4 ordered lists include repeats, nested passbands and all permutations.
    let choices = CENTERS as usize * WIDTHS.len();
    for mut code in 0..choices.pow(4) {
        let channels = std::array::from_fn(|i| {
            let choice = code % choices;
            code /= choices;
            channel(i, choice)
        });
        check_plan(&channels);
    }
}
