//! Estimate clock error once per chart, independently of the early phasing
//! vote. A six-line vote locates the left edge but cannot measure its drift.

use super::PIXELS_PER_LINE;
use super::phasing::PhasingVote;

/// A preamble lasts about 60 lines. Stop on a gap or at a hard limit so
/// subsequent chart features can never keep steering the clock.
const MAX_LINES: u16 = 80;
const END_GAP: u16 = 6;
/// A preamble must have many coherent pulses spread over at least 15 s.
const MIN_PULSES: usize = 24;
const MIN_SPAN: f64 = 30.0;
/// The largest credible slope moves the edge by 24 px in 80 lines.
const EDGE_RADIUS: f64 = 24.0;
/// Ignore tiny estimates dominated by pixel quantisation, and reject
/// implausible slopes rather than clamping and applying them (#923).
const MIN_DRIFT: f64 = 0.05;
const MAX_DRIFT: f64 = 0.30;
/// Two pixels of jitter cover the clean edge of the noisy NMF fixture.
/// Even after rejecting outliers, require a small slope uncertainty.
const INLIER_PX: f64 = 2.0;
const MAX_STD_ERROR: f64 = 0.018;

#[derive(Default)]
pub(super) struct Preamble {
    line: u16,
    missed: u16,
    points: Vec<(f64, f64)>,
}

impl Preamble {
    pub(super) fn from_lock(vote: &PhasingVote, origin: usize) -> Self {
        let mut fit = Self::default();
        for col in vote.history() {
            fit.push(col, origin);
        }
        fit
    }

    /// Columns after lock have already been aligned to zero.
    pub(super) fn finished_after(&mut self, col: Option<usize>) -> bool {
        self.push(col, 0);
        self.missed >= END_GAP || self.line >= MAX_LINES
    }

    // The line width and all column indices are below 2,000.
    #[allow(clippy::cast_precision_loss)]
    fn push(&mut self, col: Option<usize>, origin: usize) {
        self.line += 1;
        self.missed += 1;
        if let Some(col) = col {
            let half = PIXELS_PER_LINE / 2;
            let offset = (col + PIXELS_PER_LINE + half - origin) % PIXELS_PER_LINE;
            let displacement = offset as f64 - half as f64;
            if displacement.abs() <= EDGE_RADIUS {
                self.points.push((f64::from(self.line), displacement));
                self.missed = 0;
            }
        }
    }

    /// Theil–Sen slope over well-separated pairs. A split pulse can put
    /// a reported edge tens of pixels away. Such outliers must not pull
    /// the estimate, even at the start or end of the preamble.
    pub(super) fn drift(&self) -> Option<f64> {
        if self.points.len() < MIN_PULSES {
            return None;
        }
        let mut slopes = Vec::new();
        for (i, &(x, y)) in self.points.iter().enumerate() {
            for &(t, col) in &self.points[..i] {
                if x - t >= MIN_SPAN / 3.0 {
                    slopes.push((y - col) / (x - t));
                }
            }
        }
        let slope = median(&mut slopes)?;
        if !(MIN_DRIFT..=MAX_DRIFT).contains(&slope.abs()) {
            return None;
        }
        let mut offsets: Vec<_> = self.points.iter().map(|&(x, y)| y - slope * x).collect();
        let intercept = median(&mut offsets)?;
        self.reliable(slope, intercept).then_some(slope)
    }

    /// Require two thirds of the measurements to support the line.
    /// Bound the residual scatter relative to the spread in time so a
    /// short cluster cannot extrapolate a large error across a chart.
    #[allow(clippy::cast_precision_loss)]
    fn reliable(&self, slope: f64, intercept: f64) -> bool {
        let mut count = 0;
        let (mut start, mut end) = (0.0, 0.0);
        let (mut sum, mut squares, mut error) = (0.0, 0.0, 0.0);
        for &(x, y) in &self.points {
            let residual = y - (slope * x + intercept);
            if residual.abs() <= INLIER_PX {
                if count == 0 {
                    start = x;
                }
                end = x;
                count += 1;
                sum += x;
                squares += x * x;
                error += residual * residual;
            }
        }
        if count < MIN_PULSES || count * 3 < self.points.len() * 2 || end - start < MIN_SPAN {
            return false;
        }
        let n = count as f64;
        let spread = squares - sum * sum / n;
        let std_error = (error / ((n - 2.0) * spread)).sqrt();
        std_error <= MAX_STD_ERROR && slope.abs() >= 4.0 * std_error
    }
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable_by(f64::total_cmp);
    let half = values.len() / 2;
    Some(f64::midpoint(values[half], values[(values.len() - 1) / 2]))
}

#[cfg(test)]
mod tests;
