use super::*;
use crate::wefax::{phasing::pulse_column, test_fixtures as fx};

/// Replay actual rows, including the rotation that the assembler applies
/// after the vote. Return the estimate when the preamble ends.
fn fixture_drift(bytes: &[u8]) -> Option<f64> {
    let mut vote = PhasingVote::new();
    let mut rows = fx::lines(bytes).into_iter();
    let origin = rows
        .by_ref()
        .find_map(|row| {
            vote.push(pulse_column(&row));
            vote.lock()
        })
        .expect("the real preamble locks");
    let mut preamble = Preamble::from_lock(&vote, origin);
    for mut row in rows {
        row.rotate_left(origin);
        if preamble.finished_after(pulse_column(&row)) {
            break;
        }
    }
    preamble.drift()
}

#[test]
fn real_preamble_distinguishes_steady_drift_from_jitter() {
    // NMF 2026-09-24-052514. The pulse and adjacent chart border both
    // drift left by about 0.19 px/line. Large jumps are broken pulses.
    let slope = fixture_drift(fx::PHASING_WEAK).expect("coherent real drift");
    assert!((slope + 0.19).abs() < 0.025, "real slope {slope}");
    // The stronger Sep 23 band locks readily but its edges scatter.
    assert_eq!(fixture_drift(fx::PHASING_STRONG), None);
}

fn estimate(offsets: impl IntoIterator<Item = Option<i32>>) -> Option<f64> {
    let mut fit = Preamble::default();
    let width = i32::try_from(PIXELS_PER_LINE).expect("line width fits i32");
    for offset in offsets {
        let col = offset.map(|x| usize::try_from(x.rem_euclid(width)).expect("wrapped column"));
        if fit.finished_after(col) {
            break;
        }
    }
    fit.drift()
}

#[test]
fn drift_uses_elapsed_lines_across_gaps_wrap_and_outliers() {
    for direction in [-1, 1] {
        let slope = estimate((0..60).map(|n| match n % 9 {
            1 | 3 => None,
            5 => Some(19),
            _ => Some(direction * (n / 5)),
        }))
        .expect("a clear trend");
        assert!((slope - f64::from(direction) / 5.0).abs() < 0.01, "{slope}");
    }
}

#[test]
fn no_separated_pulse_pairs_leave_the_clock_alone() {
    // Repeated timestamps cannot arise from today's one-pulse-per-line
    // collector. Exercise the estimator's empty slope set directly.
    let fit = Preamble {
        points: vec![(1.0, 0.0); MIN_PULSES],
        ..Preamble::default()
    };
    assert_eq!(fit.drift(), None);
}

#[test]
fn reject_short_implausible_or_incoherent_trends() {
    for n in [6, 24, 30] {
        assert_eq!(estimate((0..n).map(|i| Some(i / 5))), None);
    }
    assert_eq!(estimate((0..60).map(|i| Some(i / 2))), None);
    assert_eq!(estimate((0..60).map(|i| Some(i / 50))), None);
    assert_eq!(estimate((0..60).map(|i| Some(i / 6 + i % 11 - 5))), None);
    assert_eq!(
        estimate((0..60).map(|i| Some((i - 30_i32).abs() / 4))),
        None
    );
}

#[test]
fn collection_is_bounded_and_stops_after_missing_pulses() {
    let mut tracker = Preamble::default();
    for n in 1..=MAX_LINES {
        assert_eq!(tracker.finished_after(Some(0)), n == MAX_LINES);
    }
    let mut tracker = Preamble::default();
    for n in 1..=END_GAP {
        assert_eq!(tracker.finished_after(None), n == END_GAP);
    }
}
