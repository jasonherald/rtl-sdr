//! How a block's wideband level is measured.
use super::*;

/// The mean and the peak of these blocks.
fn wideband(blocks: &[Vec<Complex>]) -> [Option<f64>; 2] {
    let mut wideband = health::Wideband::default();
    for block in blocks {
        wideband.add(block);
    }
    let (mean, peak) = wideband.levels();
    [mean, peak].map(|level| level.map(f64::from))
}

fn steady(amplitude: f32, pairs: usize) -> Vec<Complex> {
    vec![Complex::new(amplitude, 0.0); pairs]
}

pub(super) fn is_near(level: Option<f64>, expected: f64) -> bool {
    level.is_some_and(|level| (level - expected).abs() < TOLERANCE_DB)
}

#[test]
fn the_measured_pairs_are_spread_over_the_whole_block() {
    const PARTS: usize = 4;
    /// A quarter of the power of a tone of amplitude 1.
    const QUARTER_DB: f64 = -6.02;
    for loud in 0..PARTS {
        let amplitude = |part| if part == loud { 1.0 } else { 0.0 };
        let parts = (0..PARTS).map(|part| steady(amplitude(part), BLOCK_PAIRS / PARTS));
        let levels = wideband(&[parts.flatten().collect()]);
        let near = levels.map(|level| is_near(level, QUARTER_DB));
        assert_eq!(near, [true; 2], "part {loud}: {levels:?}");
    }
}

/// A long block says more about the mean than a short one, and a block of
/// a few pairs says nothing about the peak.
#[test]
fn a_short_block_counts_for_the_mean_by_its_length_and_only_from_a_size_for_the_peak() {
    const SHORT: usize = health::MIN_PEAK_PAIRS - 1;
    /// The loud pairs are 0.8 % of all, and have 100 times the power.
    const MEAN_DB: f64 = QUIET_DB + 2.47;
    let quiet = steady(QUIET, BLOCK_PAIRS);
    let [mean, peak] = wideband(&[quiet.clone(), steady(LOUD, SHORT)]);
    assert!(is_near(mean, MEAN_DB), "{mean:?}");
    assert!(is_near(peak, QUIET_DB), "{peak:?}");
    let [_, peak] = wideband(&[steady(LOUD, SHORT + 1), quiet]);
    assert!(is_near(peak, LOUD_DB), "{peak:?}");
}

/// The slice is 1024 pairs, spread evenly: of a full read each 16th pair.
/// All others are far louder, and half of those 16th have no power, so a
/// slice of more pairs, of fewer or of other ones has another level.
#[test]
fn no_more_and_no_fewer_than_1024_pairs_of_a_full_read_are_measured() {
    const MEASURED: usize = 1024;
    const STEP: usize = BLOCK_PAIRS / MEASURED;
    const HALF_OF_LOUD_DB: f64 = LOUD_DB - 3.01;
    let amplitude = |n: usize| match n % (2 * STEP) {
        0 => 0.0,
        STEP => LOUD,
        _ => 1.0,
    };
    let block = (0..BLOCK_PAIRS).map(|n| Complex::new(amplitude(n), 0.0));
    let levels = wideband(&[block.collect()]);
    let near = levels.map(|level| is_near(level, HALF_OF_LOUD_DB));
    assert_eq!(near, [true; 2], "{levels:?}");
}
