//! Exercise complete visits independently of USB chunk size and UI timing.
mod common;
use common::{CENTER, channel};
use sdr_scanner::cluster::{ClusterConfig, ClusterLimits, ClusterRotation, RotationError};
use sdr_scanner::{Pick, ScannerChannel};
use sdr_types::Complex;

const RATE: u32 = 200_000;
const LIMITS: ClusterLimits = ClusterLimits {
    capture_rate_hz: RATE,
    edge_guard_hz: 10_000,
    vfo_span_hz: RATE,
    min_center_hz: CENTER - 1_000_000,
    max_center_hz: CENTER + 10_000_000,
};

fn build(channels: Vec<ScannerChannel>) -> ClusterRotation {
    ClusterRotation::new(
        channels,
        LIMITS,
        CENTER,
        f64::from(RATE),
        ClusterConfig::default(),
    )
    .expect("valid rotation")
}

#[test]
fn oversized_read_stops_at_the_first_dwell_and_never_seeds_the_next_window() {
    let mut scan = build(vec![channel("a", 25_000), channel("b", 1_000_000)]);
    let burst = vec![Complex::default(); RATE as usize];
    let mut frames = Vec::new();
    for expected in [0, 1, 0] {
        assert_eq!(scan.visit().0, expected);
        frames.clear();
        assert!(
            scan.push(&burst, |block| {
                frames.push((block.end_sample, block.selection.advance));
            })
            .expect("oversized read")
        );
        // 1024-point FFT, then a 2000-sample stride. 100 ms ends
        // between frames, so only the 11th decision can advance.
        assert_eq!(frames.len(), 11);
        assert_eq!(frames[0], (1024, false));
        assert_eq!(frames[10], (21_024, true));
    }
}

#[test]
fn a_single_window_keeps_the_whole_read_across_multiple_dwells() {
    let mut scan = build(vec![channel("only", 25_000)]);
    let samples = vec![Complex::default(); RATE as usize];
    let mut dwells = 0;
    let mut end = 0;
    assert!(
        !scan
            .push(&samples, |block| {
                dwells += usize::from(block.selection.advance);
                end = block.end_sample;
            })
            .expect("single window")
    );
    assert_eq!(scan.visit(), (0, 1, CENTER));
    assert_eq!(dwells, 9);
    assert_eq!(end, 199_024);
}

fn visits(priorities: &[u8], count: usize) -> Vec<usize> {
    picks(priorities, count)
        .iter()
        .map(|visit| visit.0)
        .collect()
}

fn picks(priorities: &[u8], count: usize) -> Vec<(usize, Pick)> {
    let channels = priorities
        .iter()
        .zip(0_i32..)
        .map(|(&priority, i)| {
            let mut ch = channel("member", i * 1_000_000);
            ch.priority = priority;
            ch
        })
        .collect();
    let mut scan = build(channels);
    let samples = vec![Complex::default(); 22_000];
    (0..count)
        .map(|_| {
            let visit = (scan.visit().0, scan.pick());
            assert!(scan.push(&samples, |_| {}).expect("priority sweep"));
            visit
        })
        .collect()
}

#[test]
fn priority_sweep_resumes_regular_order_without_repeating_adjacent_windows() {
    // 4 just finished, 5 is due next. Both already get a regular visit.
    assert_eq!(
        visits(&[0, 1, 0, 1, 1, 1, 0], 11),
        [0, 1, 2, 3, 4, 1, 3, 5, 6, 0, 1]
    );
    assert_eq!(visits(&[1, 1, 1], 8), [0, 1, 2, 0, 1, 2, 0, 1]);
    assert_eq!(visits(&[1, 0], 8), [0, 1, 0, 1, 0, 1, 0, 1]);
}

/// Each rotation has one start, and no priority check is one.
#[test]
fn a_visit_says_whether_it_starts_a_rotation_or_interrupts_it() {
    use Pick::{NewRotation, PriorityCheck, SameRotation};
    assert_eq!(
        picks(&[1, 0, 0, 0, 0, 0, 0], 9),
        [
            (0, NewRotation),
            (1, SameRotation),
            (2, SameRotation),
            (3, SameRotation),
            (4, SameRotation),
            (0, PriorityCheck),
            (5, SameRotation),
            (6, SameRotation),
            (0, NewRotation),
        ]
    );
}

#[test]
fn a_free_end_of_the_range_is_found_when_its_middle_is_inside_the_passband() {
    let limits = ClusterLimits {
        min_center_hz: CENTER - 10_000,
        max_center_hz: CENTER + 10_000,
        ..LIMITS
    };
    let scan = ClusterRotation::new(
        vec![channel("carrier", 0)],
        limits,
        CENTER,
        f64::from(RATE),
        ClusterConfig::default(),
    )
    .expect("narrow legal range");
    assert!((6_251..=10_000).contains(&scan.visit().2.abs_diff(CENTER)));
}

#[test]
fn avoid_dc_when_possible_and_honor_fixed_bounds_when_it_is_not() {
    let at_dc = channel("center", 0);
    let scan = build(vec![at_dc.clone()]);
    assert!(scan.visit().2.abs_diff(CENTER) > 6_250);
    let fixed = ClusterLimits {
        min_center_hz: CENTER,
        max_center_hz: CENTER,
        ..LIMITS
    };
    let pinned = ClusterRotation::new(
        vec![at_dc],
        fixed,
        CENTER,
        f64::from(RATE),
        ClusterConfig::default(),
    )
    .expect("pinned center");
    assert_eq!(pinned.visit(), (0, 1, CENTER));
    assert!(matches!(
        ClusterRotation::new(
            Vec::new(),
            fixed,
            CENTER,
            f64::from(RATE),
            ClusterConfig::default()
        ),
        Err(RotationError::Empty)
    ));
}

const WIDE_RATE: u32 = 2_500_000;
const WIDE: ClusterLimits = ClusterLimits {
    capture_rate_hz: WIDE_RATE,
    edge_guard_hz: WIDE_RATE / 10,
    vfo_span_hz: WIDE_RATE,
    ..LIMITS
};

/// Channels this far apart touch with a filter of the same width, and overlap
/// with a wide one.
const SPACING_HZ: i32 = 12_500;
const NARROW_FILTER_HZ: f64 = 12_500.0;
const WIDE_FILTER_HZ: f64 = 20_000.0;

/// Wide filters on a raster, with narrow ones halfway between them. All of
/// them overlap, over about 190 kHz.
fn overlapping_run() -> Vec<ScannerChannel> {
    alternating(15)
}

fn run_member(n: i32, bandwidth: f64) -> ScannerChannel {
    ScannerChannel {
        bandwidth,
        ..channel("run", n * SPACING_HZ)
    }
}

fn alternating(count: i32) -> Vec<ScannerChannel> {
    let filter = |n| [WIDE_FILTER_HZ, NARROW_FILTER_HZ][usize::from(n % 2 != 0)];
    (0..count).map(|n| run_member(n, filter(n))).collect()
}

fn rotation(
    channels: Vec<ScannerChannel>,
    limits: ClusterLimits,
) -> Result<ClusterRotation, RotationError> {
    let config = ClusterConfig::default();
    ClusterRotation::new(channels, limits, CENTER, f64::from(WIDE_RATE), config)
}

/// The channels in the middle of the run have no free spectrum near them, so
/// one window cannot tell their noise. Two can.
#[test]
fn a_window_with_too_few_noise_references_is_split_and_loses_no_channel() {
    let mut channels = overlapping_run();
    channels.push(channel("apart", 1_000_000));
    let count = channels.len();
    let mut scan = rotation(channels, WIDE).expect("two windows");
    let samples = vec![Complex::default(); WIDE_RATE as usize / 2];
    let mut watched = 0;
    for window in 0..2 {
        let (index, windows, center) = scan.visit();
        assert_eq!((index, windows), (window, 2));
        assert!((WIDE.min_center_hz..=WIDE.max_center_hz).contains(&center));
        watched += scan.watched();
        assert!(scan.push(&samples, |_| {}).expect("one visit"));
    }
    assert_eq!(watched, count);
}

/// The windows of a list, each with how many channels it has.
fn sizes(channels: Vec<ScannerChannel>) -> Vec<usize> {
    let count = channels.len();
    let mut scan = rotation(channels, WIDE).expect("a plan");
    let samples = vec![Complex::default(); WIDE_RATE as usize / 2];
    let windows = scan.visit().1;
    let sizes: Vec<_> = (0..windows)
        .map(|_| {
            let watched = scan.watched();
            assert_eq!(scan.push(&samples, |_| {}).expect("IQ"), windows > 1);
            watched
        })
        .collect();
    assert_eq!(sizes.iter().sum::<usize>(), count);
    sizes
}

/// Each window takes as many channels as the detector can tell apart, and
/// what a cut leaves over shares the next window with its neighbors.
#[test]
fn a_cut_leaves_windows_as_long_as_the_detector_allows() {
    let equal = |n| run_member(n, WIDE_FILTER_HZ);
    assert_eq!(sizes(alternating(24)).len(), 2);
    assert_eq!(sizes((0..80).map(equal).collect()).len(), 4);
    // The order of the bookmarks does not matter.
    let mut shuffled = alternating(24);
    shuffled
        .sort_by_key(|channel| channel.frequency_hz() / u64::from(SPACING_HZ.unsigned_abs()) % 7);
    assert_eq!(sizes(shuffled).len(), 2);
}

/// A carrier in the middle of the list is at the midpoint of the window. In
/// the center of the capture the detector would remove it with the DC.
#[test]
fn the_center_of_an_odd_raster_is_between_two_channels() {
    for count in [1, 3, 41, 79] {
        let members: Vec<_> = (0..count).map(|n| channel("raster", n * 25_000)).collect();
        let hz: Vec<_> = members.iter().map(ScannerChannel::frequency_hz).collect();
        let far = ClusterLimits {
            min_center_hz: CENTER - 10_000_000,
            ..WIDE
        };
        // The current tune is out of reach.
        let config = ClusterConfig::default();
        let rate = f64::from(WIDE_RATE);
        let scan = ClusterRotation::new(members, far, 0, rate, config).expect("one window");
        let (_, windows, center) = scan.visit();
        assert_eq!(windows, 1);
        assert!(hz.iter().all(|hz| hz.abs_diff(center) > 6_250), "{count}");
    }
}

/// A client that asks for one tune does not get two visits.
#[test]
fn a_window_at_a_fixed_center_is_not_split() {
    let middle = CENTER + 100_000;
    let fixed = ClusterLimits {
        min_center_hz: middle,
        max_center_hz: middle,
        ..WIDE
    };
    assert!(rotation(overlapping_run(), fixed).is_err());
}
