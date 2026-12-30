//! Frequency axis formatting and grid-line computation.
//!
//! Provides smart frequency formatting ("100.000 MHz", "7.055 MHz",
//! "1090.400 MHz") and grid-line placement logic for FFT plot and waterfall
//! axes.

/// Threshold above which to display in MHz.
const MHZ_THRESHOLD: f64 = 1_000_000.0;
/// Threshold above which to display in kHz.
const KHZ_THRESHOLD: f64 = 1_000.0;

/// Hz per MHz.
const HZ_PER_MHZ: f64 = 1_000_000.0;
/// Hz per kHz.
const HZ_PER_KHZ: f64 = 1_000.0;

/// Format a frequency in Hz to a human-readable string with appropriate unit.
///
/// A frequency from 1 GHz stays in megahertz, as the labels of the
/// spectrum's grid do. Three decimals of a gigahertz are a megahertz, which
/// cannot tell two signals less than 1 MHz apart (#1216).
///
/// # Examples
///
/// ```
/// # use sdr_ui::spectrum::frequency_axis::format_frequency;
/// assert_eq!(format_frequency(100_000_000.0), "100.000 MHz");
/// assert_eq!(format_frequency(1_090_400_000.0), "1090.400 MHz");
/// assert_eq!(format_frequency(7_055_000.0), "7.055 MHz");
/// assert_eq!(format_frequency(455.0), "455.0 Hz");
/// ```
pub fn format_frequency(hz: f64) -> String {
    let abs = hz.abs();
    let sign = if hz < 0.0 { "-" } else { "" };

    if abs >= MHZ_THRESHOLD {
        format!("{sign}{:.3} MHz", abs / HZ_PER_MHZ)
    } else if abs >= KHZ_THRESHOLD {
        format!("{sign}{:.1} kHz", abs / HZ_PER_KHZ)
    } else {
        format!("{sign}{abs:.1} Hz")
    }
}

/// Decimals of a megahertz label, at the least. It is what the status bar
/// and the bookmarks show.
const MHZ_MIN_DECIMALS: usize = 3;
/// Decimals of a kilohertz or hertz label, at the least.
const KHZ_MIN_DECIMALS: usize = 1;

/// The unit and the precision that all labels of one axis share.
///
/// [`format_frequency`] chooses both per value, with a fixed number of
/// decimals: three of a megahertz, one of a kilohertz. Grid lines closer
/// than that last digit would share its label (#1081).
#[derive(Clone, Copy)]
struct AxisFormat {
    unit_hz: f64,
    unit: &'static str,
    decimals: usize,
}

impl AxisFormat {
    /// For lines `step_hz` apart, on an axis that reaches `farthest_hz`
    /// from zero. An axis above 1 GHz stays in megahertz: a step of the
    /// grid is easier to read in kilohertz after the point than in further
    /// decimals of a gigahertz.
    fn new(farthest_hz: f64, step_hz: f64) -> Self {
        let (unit_hz, unit, least) = if farthest_hz >= MHZ_THRESHOLD {
            (HZ_PER_MHZ, "MHz", MHZ_MIN_DECIMALS)
        } else if farthest_hz >= KHZ_THRESHOLD {
            (HZ_PER_KHZ, "kHz", KHZ_MIN_DECIMALS)
        } else {
            (1.0, "Hz", KHZ_MIN_DECIMALS)
        };
        Self {
            unit_hz,
            unit,
            decimals: decimals_between(step_hz, unit_hz).max(least),
        }
    }

    fn label(self, hz: f64) -> String {
        let Self {
            unit_hz,
            unit,
            decimals,
        } = self;
        let sign = if hz < 0.0 { "-" } else { "" };
        format!("{sign}{:.decimals$} {unit}", hz.abs() / unit_hz)
    }
}

/// The digits after the decimal point that tell apart two values
/// `step_hz` from each other, written in a unit of `unit_hz`.
///
/// The steps of the grid are whole hertz, so the digits end at one hertz.
fn decimals_between(step_hz: f64, unit_hz: f64) -> usize {
    // What the last digit stands for, in hertz.
    let mut digit_hz = unit_hz;
    let mut decimals = 0;
    // The remainder of whole numbers is zero or at least one.
    while digit_hz > 1.0 && step_hz % digit_hz >= 0.5 {
        digit_hz /= 10.0;
        decimals += 1;
    }
    decimals
}

/// How many grid lines one label can take, from all lines labelled to
/// every fifth, in the 1-2-5 steps of the grid itself.
const DENSER_LABEL_STRIDES: [u32; 3] = [1, 2, 5];
/// The fewest labels: one for every tenth line.
const SPARSEST_LABEL_STRIDE: u32 = 10;

/// Candidate step sizes in Hz, from small to large.
/// Each step divides common bandwidth ranges into sensible intervals.
const STEP_CANDIDATES: &[f64] = &[
    1.0,
    2.0,
    5.0,
    10.0,
    20.0,
    50.0,
    100.0,
    200.0,
    500.0,
    1_000.0, // 1 kHz
    2_000.0,
    5_000.0,
    10_000.0, // 10 kHz
    20_000.0,
    50_000.0,
    100_000.0, // 100 kHz
    200_000.0,
    500_000.0,
    1_000_000.0, // 1 MHz
    2_000_000.0,
    5_000_000.0,
    10_000_000.0, // 10 MHz
    20_000_000.0,
    50_000_000.0,
    100_000_000.0, // 100 MHz
    200_000_000.0,
    500_000_000.0,
    1_000_000_000.0, // 1 GHz
];

/// Compute grid line positions and labels for a frequency axis.
///
/// Returns a list of `(frequency_hz, label)` pairs spaced at round intervals
/// that produce at most `max_lines` grid lines within the given range. All
/// labels of one call have the same unit and precision, with as many
/// decimals as the spacing needs.
///
/// # Arguments
///
/// * `start_hz` — Left edge of the display in Hz.
/// * `end_hz` — Right edge of the display in Hz.
/// * `max_lines` — Maximum number of grid lines desired.
#[allow(clippy::cast_precision_loss)]
pub fn compute_grid_lines(start_hz: f64, end_hz: f64, max_lines: usize) -> Vec<(f64, String)> {
    if max_lines == 0 || end_hz <= start_hz {
        return Vec::new();
    }

    let span = end_hz - start_hz;

    // Find the smallest step that gives at most `max_lines` lines.
    // Use strict `<` because the line count is `floor(span/step) + 1` in the
    // worst case (when both range endpoints align to a step boundary).
    let step = STEP_CANDIDATES
        .iter()
        .copied()
        .find(|&s| (span / s) < max_lines as f64)
        .unwrap_or(span * 2.0); // fallback: step > span guarantees at most 1 line

    // First grid line at or after start_hz, snapped to `step`.
    let first = (start_hz / step).ceil() * step;
    let format = AxisFormat::new(start_hz.abs().max(end_hz.abs()), step);

    let mut lines = Vec::new();
    let mut freq = first;
    while freq <= end_hz {
        lines.push((freq, format.label(freq)));
        freq += step;
    }

    lines
}

/// The lines of one axis whose labels to draw, on a plot that gives each
/// hertz `px_per_hz` and ends at `end_hz`: all of `lines` when a label
/// `label_px` wide fits between two of them. Otherwise every second, fifth
/// or tenth, counted from zero hertz, so that the choice does not change
/// while the view pans.
///
/// A label that starts nearer to the plot's right edge than it is wide is
/// cut there. A view can hold no chosen line whose label is seen whole, or
/// no chosen line at all. It gets one label, on the middle one of the
/// lines that have the room. A plot narrower than a label has no such
/// line, and labels its first, which shows the most of the label.
pub fn lines_to_label(
    lines: &[(f64, String)],
    end_hz: f64,
    px_per_hz: f64,
    label_px: f64,
) -> Vec<&(f64, String)> {
    let [first, second, ..] = lines else {
        // One line, or none, has no spacing and no neighbour.
        return lines.iter().collect();
    };
    let step_hz = second.0 - first.0;
    let stride = DENSER_LABEL_STRIDES
        .into_iter()
        .find(|&lines_per_label| step_hz * px_per_hz * f64::from(lines_per_label) >= label_px)
        .unwrap_or(SPARSEST_LABEL_STRIDE);
    let labelled_every_hz = step_hz * f64::from(stride);
    // The lines are whole multiples of the step, so the remainder of one
    // that is not chosen is a step at the least.
    let chosen: Vec<_> = lines
        .iter()
        .filter(|(hz, _)| (hz % labelled_every_hz).abs() < step_hz / 2.0)
        .collect();
    let has_room = |hz: f64| (end_hz - hz) * px_per_hz >= label_px;
    if chosen.iter().any(|(hz, _)| has_room(*hz)) {
        return chosen;
    }
    // The lines ascend, so the ones with room come first.
    let with_room = lines.partition_point(|(hz, _)| has_room(*hz));
    lines.get(with_room / 2).into_iter().collect()
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;

    #[test]
    fn format_hz() {
        assert_eq!(format_frequency(455.0), "455.0 Hz");
        assert_eq!(format_frequency(0.0), "0.0 Hz");
    }

    #[test]
    fn format_khz() {
        assert_eq!(format_frequency(7_055.0), "7.1 kHz");
        assert_eq!(format_frequency(1_000.0), "1.0 kHz");
    }

    #[test]
    fn format_mhz() {
        assert_eq!(format_frequency(100_000_000.0), "100.000 MHz");
        assert_eq!(format_frequency(433_500_000.0), "433.500 MHz");
        assert_eq!(format_frequency(7_055_000.0), "7.055 MHz");
    }

    /// From 1 GHz the unit stays megahertz, so the last digit is still a
    /// kilohertz and two signals 100 kHz apart read differently (#1216).
    #[test]
    fn format_stays_in_megahertz_from_one_gigahertz() {
        assert_eq!(format_frequency(1_000_000_000.0), "1000.000 MHz");
        assert_eq!(format_frequency(1_200_000_000.0), "1200.000 MHz");
        assert_eq!(format_frequency(2_400_000_000.0), "2400.000 MHz");
        assert_eq!(format_frequency(1_090_400_000.0), "1090.400 MHz");
        assert_eq!(format_frequency(1_090_500_000.0), "1090.500 MHz");
        assert_eq!(format_frequency(-1_090_400_000.0), "-1090.400 MHz");
    }

    /// The readouts and the labels of the grid write the same text for a
    /// line above 1 GHz, so the status bar and the axis agree (#1216).
    #[test]
    fn the_readouts_and_the_grid_agree_above_one_gigahertz() {
        const START_HZ: f64 = 1_088_750_000.0;
        const END_HZ: f64 = 1_091_250_000.0;
        const MAX_LINES: usize = 10;

        let lines = compute_grid_lines(START_HZ, END_HZ, MAX_LINES);

        assert!(lines.len() > 1, "{lines:?}");
        for (hz, label) in &lines {
            assert_eq!(label, &format_frequency(*hz));
        }
    }

    #[test]
    fn format_negative() {
        assert_eq!(format_frequency(-100_000_000.0), "-100.000 MHz");
    }

    #[test]
    fn grid_lines_empty_on_zero_max() {
        let lines = compute_grid_lines(0.0, 1_000_000.0, 0);
        assert_eq!(lines, [] as [(f64, std::string::String); 0]);
    }

    #[test]
    fn grid_lines_empty_on_inverted_range() {
        let lines = compute_grid_lines(1_000_000.0, 0.0, 10);
        assert_eq!(lines, [] as [(f64, std::string::String); 0]);
    }

    #[test]
    fn grid_lines_reasonable_count() {
        // 2 MHz span, up to 10 lines
        let lines = compute_grid_lines(99_000_000.0, 101_000_000.0, 10);
        assert_ne!(lines, [] as [(f64, std::string::String); 0]);
        assert!(
            lines.len() <= 10,
            "expected at most 10 lines, got {}",
            lines.len()
        );
    }

    #[test]
    fn grid_lines_within_range() {
        let start = 100_000_000.0;
        let end = 102_000_000.0;
        let lines = compute_grid_lines(start, end, 10);
        for (freq, _label) in &lines {
            assert!(
                *freq >= start && *freq <= end,
                "grid line {freq} outside range [{start}, {end}]"
            );
        }
    }

    /// The labels of an axis `span` wide around `center`, as the plot
    /// asks for them.
    fn labels(center: f64, span: f64) -> Vec<String> {
        let lines = compute_grid_lines(center - span / 2.0, center + span / 2.0, PLOT_LINES);
        lines.into_iter().map(|(_, label)| label).collect()
    }

    /// As many lines as the plot asks for.
    const PLOT_LINES: usize = crate::spectrum::fft_plot::FREQ_GRID_LINE_COUNT;
    const CENTERS: [f64; 3] = [100_000_000.0, 999_500_000.0, 1_700_000_000.0];

    /// Spans from 1 kHz to 10 MHz, half as wide again at each step, so that
    /// every grid step in between is used.
    fn spans() -> impl Iterator<Item = f64> {
        std::iter::successors(Some(1_000.0), |span| Some(span * 1.5))
            .take_while(|span| *span < 10_000_000.0)
            .chain([2_500_000.0, 4_000.0, 10_000_000.0])
    }

    /// Three decimals of a gigahertz are a megahertz, so lines 500 kHz
    /// apart shared a label, and so did any lines under 1 kHz apart
    /// (#1081).
    #[test]
    fn grid_labels_are_unique_at_every_step() {
        for center in CENTERS {
            for span in spans() {
                let labels = labels(center, span);
                let mut unique = labels.clone();
                unique.dedup();
                assert_eq!(unique, labels, "{center} Hz, {span} Hz wide");
                assert!(labels.len() > 1, "{center} Hz, {span} Hz wide");
            }
        }
    }

    #[test]
    fn grid_label_matches_line_frequency() {
        for center in CENTERS {
            for span in spans() {
                let start = center - span / 2.0;
                for (hz, label) in compute_grid_lines(start, start + span, PLOT_LINES) {
                    let (number, unit) = label.split_once(' ').expect("number and unit");
                    let unit_hz = [("MHz", HZ_PER_MHZ), ("kHz", HZ_PER_KHZ), ("Hz", 1.0)]
                        .into_iter()
                        .find_map(|(name, hz)| (name == unit).then_some(hz))
                        .expect("a unit of the axis");
                    let read: f64 = number.parse().expect("a number");
                    // No step is under a hertz.
                    assert!((read * unit_hz - hz).abs() < 0.5, "{label} for {hz} Hz");
                }
            }
        }
    }

    /// The views that the issue names.
    #[test]
    fn grid_labels_follow_the_step() {
        assert_eq!(
            labels(1_090_000_000.0, 2_500_000.0),
            [
                "1089.000 MHz",
                "1089.500 MHz",
                "1090.000 MHz",
                "1090.500 MHz",
                "1091.000 MHz"
            ]
        );
        assert_eq!(
            labels(146_520_000.0, 4_000.0)[..3],
            ["146.5180 MHz", "146.5185 MHz", "146.5190 MHz"]
        );
        // Down to the finest step, which is a hertz.
        assert_eq!(
            labels(146_520_000.0, 4.0),
            [
                "146.519998 MHz",
                "146.519999 MHz",
                "146.520000 MHz",
                "146.520001 MHz",
                "146.520002 MHz"
            ]
        );
        // A view that the old labels were right for keeps them.
        assert_eq!(
            labels(100_000_000.0, 2_000_000.0),
            [
                "99.000 MHz",
                "99.500 MHz",
                "100.000 MHz",
                "100.500 MHz",
                "101.000 MHz"
            ]
        );
    }

    /// One unit and one precision for a whole axis, also where it crosses
    /// a unit boundary or zero.
    #[test]
    fn grid_labels_share_one_format() {
        assert_eq!(
            labels(1_000_000_000.0, 2_000_000.0),
            [
                "999.000 MHz",
                "999.500 MHz",
                "1000.000 MHz",
                "1000.500 MHz",
                "1001.000 MHz"
            ]
        );
        assert_eq!(
            labels(0.0, 2_000_000.0),
            [
                "-1.000 MHz",
                "-0.500 MHz",
                "0.000 MHz",
                "0.500 MHz",
                "1.000 MHz"
            ]
        );
        // The end that is farther from zero decides the unit.
        assert_eq!(labels(-500_000.0, 2_000_000.0)[0], "-1.500 MHz");
        assert_eq!(labels(500_000.0, 2_000_000.0)[0], "-0.500 MHz");
        assert_eq!(
            labels(500_000.0, 400_000.0)[..3],
            ["300.0 kHz", "350.0 kHz", "400.0 kHz"]
        );
        assert_eq!(
            labels(7_000.0, 400.0)[..3],
            ["6.80 kHz", "6.85 kHz", "6.90 kHz"]
        );
        assert_eq!(
            labels(500.0, 400.0)[..3],
            ["300.0 Hz", "350.0 Hz", "400.0 Hz"]
        );
    }

    /// The frequencies, in megahertz, that get a label when each line of
    /// `lines` has `spacing_px` and a label takes `label_px`. The view ends
    /// half a step past its last line, as each view of these tests does.
    fn labelled_mhz(lines: &[(f64, String)], spacing_px: f64, label_px: f64) -> Vec<f64> {
        let step_hz = lines[1].0 - lines[0].0;
        let end_hz = lines[lines.len() - 1].0 + step_hz / 2.0;
        lines_to_label(lines, end_hz, spacing_px / step_hz, label_px)
            .into_iter()
            .map(|(hz, _)| hz / HZ_PER_MHZ)
            .collect()
    }

    /// Megahertz labels above 1 GHz are longer than the gigahertz ones
    /// were. A narrow plot labels every second, fifth or tenth line, so
    /// that no label runs into the next (#1081).
    #[test]
    fn labels_are_thinned_until_they_fit() {
        const LABEL_PX: f64 = 80.0;
        // Lines every 500 kHz from 1089 to 1091 MHz.
        let lines = compute_grid_lines(1_088_750_000.0, 1_091_250_000.0, PLOT_LINES);

        let all = [1089.0, 1089.5, 1090.0, 1090.5, 1091.0];
        assert_eq!(labelled_mhz(&lines, 200.0, LABEL_PX), all);
        assert_eq!(labelled_mhz(&lines, LABEL_PX, LABEL_PX), all);
        assert_eq!(
            labelled_mhz(&lines, 79.0, LABEL_PX),
            [1089.0, 1090.0, 1091.0]
        );
        // The label of 1091 MHz is cut by the plot's right edge here. It
        // stays, as the others are seen whole.
        assert_eq!(
            labelled_mhz(&lines, 40.0, LABEL_PX),
            [1089.0, 1090.0, 1091.0]
        );
        assert_eq!(labelled_mhz(&lines, 39.0, LABEL_PX), [1090.0]);
        // The narrowest plot that shows the label of 1090 MHz whole.
        assert_eq!(labelled_mhz(&lines, 32.0, LABEL_PX), [1090.0]);
    }

    /// A label nearer to the plot's right edge than it is wide is cut
    /// there. When every chosen label is, the axis would show none, so the
    /// label goes to a line that has the room. A plot narrower than one
    /// label labels its first line, which shows the most of it.
    #[test]
    fn a_label_cut_by_the_right_edge_moves_to_a_line_with_room() {
        const LABEL_PX: f64 = 60.0;
        const START_HZ: f64 = 1_088_200_000.0;
        const END_HZ: f64 = 1_090_000_000.0;
        // Lines every 200 kHz. Every tenth is a multiple of 2 MHz, which is
        // 1090 MHz alone, on the right edge.
        let lines = compute_grid_lines(START_HZ, END_HZ, PLOT_LINES);
        assert_eq!(lines.len(), 10);
        let labelled = |width_px: f64| -> Vec<f64> {
            lines_to_label(&lines, END_HZ, width_px / (END_HZ - START_HZ), LABEL_PX)
                .into_iter()
                .map(|(hz, _)| hz / HZ_PER_MHZ)
                .collect()
        };

        // The first three lines have the room. The label takes the middle one.
        assert_eq!(labelled(80.0), [1088.4]);
        assert_eq!(labelled(50.0), [1088.2]);
        // A plot of no width, or of one that is not known, is narrower
        // than any label.
        assert_eq!(labelled(0.0), [1088.2]);
        assert_eq!(labelled(f64::NAN), [1088.2]);

        // The same on the usual view, of 1088.75 to 1091.25 MHz.
        let lines = compute_grid_lines(1_088_750_000.0, 1_091_250_000.0, PLOT_LINES);
        assert_eq!(labelled_mhz(&lines, 16.0, 80.0), [1089.0]);
    }

    /// A label belongs to a frequency, not to a place in the view: panning
    /// by one line must not move the labels to the lines in between.
    #[test]
    fn thinned_labels_stay_on_their_lines_while_the_view_pans() {
        const STEP_HZ: f64 = 500_000.0;
        let mut seen = std::collections::BTreeMap::new();
        for shift in 0..8 {
            let start = 1_088_750_000.0 + f64::from(shift) * STEP_HZ;
            let lines = compute_grid_lines(start, start + 2_500_000.0, PLOT_LINES);
            let labelled = labelled_mhz(&lines, 60.0, 80.0);
            for (hz, label) in &lines {
                let mhz = hz / HZ_PER_MHZ;
                let earlier = seen.insert(label.clone(), labelled.contains(&mhz));
                assert!(
                    earlier.is_none_or(|was| was == labelled.contains(&mhz)),
                    "{label} at shift {shift}"
                );
            }
            assert!(!labelled.is_empty(), "shift {shift}");
        }
    }

    /// Every fifth line counted from zero hertz can be a line that the
    /// view does not hold. The view still gets a label, on a line that has
    /// the room for it.
    #[test]
    fn a_view_without_a_chosen_line_labels_a_line_with_room() {
        // Lines at 100.5, 101.0, 101.5 and 102.0 MHz, 30 px apart, on a
        // plot of 120 px. Every fifth is a multiple of 2.5 MHz. A label of
        // 80 px is seen whole on the first line alone.
        let lines = compute_grid_lines(100_250_000.0, 102_250_000.0, PLOT_LINES);
        assert_eq!(lines.len(), 4);
        assert_eq!(labelled_mhz(&lines, 30.0, 80.0), [100.5]);
        // With room on every line, it is the middle one.
        assert_eq!(
            lines_to_label(&lines, f64::INFINITY, 30.0 / 500_000.0, 80.0),
            [&lines[2]]
        );

        // Every fifth of these is 1092.5 MHz, and no tenth is in view.
        let lines = compute_grid_lines(1_091_750_000.0, 1_094_250_000.0, PLOT_LINES);
        assert_eq!(labelled_mhz(&lines, 30.0, 80.0), [1092.5]);
        assert_eq!(labelled_mhz(&lines, 15.0, 80.0), [1092.0]);
    }

    /// On any plot, wide or narrow, the axis has a label that starts inside
    /// it, and a whole one where a line has the room. No label reaches the
    /// next one.
    #[test]
    fn labels_never_overlap_and_never_all_vanish() {
        const LABEL_PX: f64 = 80.0;
        for center in CENTERS {
            for span in spans() {
                // Centres off the round frequencies, where the chosen
                // lines are least likely to be in view.
                for nudge in [0.0, 0.125, 0.37] {
                    let start = center + span * nudge - span / 2.0;
                    let lines = compute_grid_lines(start, start + span, PLOT_LINES);
                    for width_px in [40.0, 90.0, 150.0, 320.0, 700.0, 1600.0] {
                        let px_per_hz = width_px / span;
                        let end = start + span;
                        let chosen = lines_to_label(&lines, end, px_per_hz, LABEL_PX);
                        let at_px: Vec<f64> = chosen.iter().map(|(hz, _)| hz * px_per_hz).collect();
                        let view = format!("{start} Hz, {span} Hz wide, {width_px} px");
                        assert!(
                            at_px.windows(2).all(|pair| pair[1] - pair[0] >= LABEL_PX),
                            "{view}: {at_px:?}"
                        );
                        let whole = |hz: f64| (end - hz) * px_per_hz >= LABEL_PX;
                        assert!(chosen.iter().any(|(hz, _)| *hz < end), "{view}");
                        assert!(
                            chosen.iter().any(|(hz, _)| whole(*hz))
                                || !lines.iter().any(|(hz, _)| whole(*hz)),
                            "{view}: {at_px:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_single_line_keeps_its_label() {
        let one = [(1_090_000_000.0, "1090.000 MHz".to_string())];
        assert_eq!(lines_to_label(&one, 1_090_000_000.0, 0.0, 80.0).len(), 1);
        assert_eq!(lines_to_label(&[], 1_090_000_000.0, 0.0, 80.0).len(), 0);
    }

    #[test]
    fn grid_lines_are_sorted() {
        let lines = compute_grid_lines(88_000_000.0, 108_000_000.0, 20);
        for pair in lines.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "grid lines should be ascending: {} >= {}",
                pair[0].0,
                pair[1].0
            );
        }
    }
}
