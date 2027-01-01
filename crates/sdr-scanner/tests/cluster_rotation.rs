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
fn endpoints_can_avoid_dc_when_every_interior_candidate_is_inside_the_passband() {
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
    assert_eq!(scan.visit().2.abs_diff(CENTER), 10_000);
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
