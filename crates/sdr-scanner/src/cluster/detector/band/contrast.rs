//! Distinguish calls on neighboring NFM channels using the shared power sums.

use super::{Edge, GUARD_BINS, Passband, STRIP_BINS};

// A concentrated signal must exceed the remaining half by 6 dB.
// This also rejects raised in-band noise between distant reference strips.
const CONCENTRATION: f64 = 4.0;
// If the peak sits to one side, distinguish an in-band offset from
// the same carrier seen through both sides of a shared boundary.
const EDGE_RATIO: f64 = 2.0;

// Adjacent equal-width filters with too little space for a full guarded
// reference strip share an ambiguous edge. Keep indices in snapshot order
// even on a downward sweep. Leave sparse and overlapping pairs alone.
#[allow(
    clippy::cast_precision_loss,
    reason = "small fixed FFT guard and strip widths"
)]
pub(super) fn packed_channels(passbands: &[Passband], bins_per_hz: f64) -> Vec<bool> {
    let min_gap = (2 * GUARD_BINS + STRIP_BINS) as f64;
    let mut order: Vec<_> = (0..passbands.len()).collect();
    order.sort_unstable_by(|&a, &b| passbands[a].offset.total_cmp(&passbands[b].offset));
    let mut packed = vec![false; passbands.len()];
    for pair in order.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let (left, right) = (&passbands[a], &passbands[b]);
        let gap = (right.offset - left.offset - left.bandwidth) * bins_per_hz;
        if left.bandwidth.to_bits() == right.bandwidth.to_bits() && (0.0..min_gap).contains(&gap) {
            packed[a] = true;
            packed[b] = true;
        }
    }
    packed
}

// Precompute the boundaries of three overlapping half-channel slices.
// A localized signal can fall in any of them, including the outer halves.
// Only compare across an edge if that entire neighboring slice was sampled.
pub(super) struct Contrast {
    lower: Edge,
    middle: Edge,
    upper: Edge,
    below: Option<Edge>,
    above: Option<Edge>,
}

impl Contrast {
    pub(super) fn new(low: f64, high: f64, nyquist: f64) -> Self {
        let half = (high - low) * 0.5;
        Self {
            lower: Edge::new(low + half * 0.5),
            middle: Edge::new(low + half),
            upper: Edge::new(high - half * 0.5),
            below: (low - half >= 0.5).then(|| Edge::new(low - half)),
            above: (high + half <= nyquist).then(|| Edge::new(high + half)),
        }
    }

    pub(super) fn accepts(&self, prefix: &[f64], low: f64, high: f64) -> bool {
        let inner = self.upper.integral(prefix) - self.lower.integral(prefix);
        if inner > CONCENTRATION * (high - low - inner) {
            return true;
        }
        let mid = self.middle.integral(prefix);
        let left = mid - low;
        let right = high - mid;
        if left > CONCENTRATION * right {
            return self
                .below
                .as_ref()
                .is_some_and(|edge| left > EDGE_RATIO * (low - edge.integral(prefix)));
        }
        right > CONCENTRATION * left
            && self
                .above
                .as_ref()
                .is_some_and(|edge| right > EDGE_RATIO * (edge.integral(prefix) - high))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_edge_samples_cannot_be_assumed_quiet() {
        let mut prefix = [0.0; 102];
        prefix[2..].fill(1.0);
        let left = Contrast::new(0.5, 40.5, 100.5);
        assert!(!left.accepts(&prefix, 0.0, 1.0));
        prefix[2..100].fill(0.0);
        let right = Contrast::new(60.5, 100.5, 100.5);
        assert!(!right.accepts(&prefix, 0.0, 1.0));
    }

    #[test]
    fn ambiguous_edge_needs_more_than_twice_the_outside_power() {
        let contrast = Contrast::new(40.0, 80.0, 120.5);
        let mut prefix = [0.0; 122];
        // 1 unit just below the shared boundary, then 2 just above it.
        prefix[40..].fill(1.0);
        prefix[41..].fill(3.0);
        assert!(!contrast.accepts(&prefix, 1.0, 3.0));
        prefix[41..].fill(3.1);
        assert!(contrast.accepts(&prefix, 1.0, 3.1));
    }
}
