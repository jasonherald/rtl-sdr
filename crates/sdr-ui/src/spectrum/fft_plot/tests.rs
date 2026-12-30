//! Tests of the spectrum plot: where a bin and a grid label land.
use super::*;

/// Reference scenario: scanner channels span 144–148 MHz
/// (4 MHz wide), active channel sits at 146 MHz with a
/// 250 kHz FFT. The active centre should land at exactly
/// the middle of an 800 px-wide canvas (50% in, 400 px).
#[test]
fn bin_to_locked_x_centres_active_channel() {
    let n_bins = 1024;
    let full_bw = 250_000.0;
    let active_hz = 146_000_000.0;
    let axis_min = 144_000_000.0;
    let axis_max = 148_000_000.0;
    let w = 800.0;

    // The mid-bin (n_bins/2) corresponds to bin_freq_relative = 0,
    // i.e. exactly at active_channel_hz. For odd offsets the
    // bin numbering means the closest "centre bin" is
    // n_bins/2; check that one.
    let mid_bin = n_bins / 2;
    let x = bin_to_locked_x(mid_bin, n_bins, full_bw, active_hz, axis_min, axis_max, w);
    // Expected: w * (146M - 144M) / (148M - 144M) = w * 0.5 = 400.0
    // Mid-bin is one bin above true centre because of the
    // (i / (n-1)) projection — small offset, well within
    // 1 px on an 800 px canvas.
    assert!((x - 400.0).abs() < 1.0, "expected ~400.0, got {x}");
}

/// Endpoint behaviour: bin 0 must land at the leading edge
/// of the active channel's slice (active - bw/2), and the
/// final bin must land at the trailing edge (active + bw/2).
#[test]
fn bin_to_locked_x_endpoints_align_with_channel_edges() {
    let n_bins = 1024;
    let full_bw = 250_000.0;
    let active_hz = 146_000_000.0;
    let axis_min = 144_000_000.0;
    let axis_max = 148_000_000.0;
    let w = 800.0;

    // bin 0 → active - bw/2 = 145.875 MHz → x = 800 * (145.875M - 144M) / 4M = 375.0
    let x_first = bin_to_locked_x(0, n_bins, full_bw, active_hz, axis_min, axis_max, w);
    assert!(
        (x_first - 375.0).abs() < 0.1,
        "expected ~375.0 for bin 0, got {x_first}",
    );

    // bin n-1 → active + bw/2 = 146.125 MHz → x = 800 * (146.125M - 144M) / 4M = 425.0
    let x_last = bin_to_locked_x(
        n_bins - 1,
        n_bins,
        full_bw,
        active_hz,
        axis_min,
        axis_max,
        w,
    );
    assert!(
        (x_last - 425.0).abs() < 0.1,
        "expected ~425.0 for last bin, got {x_last}",
    );
}

/// Active channel near the lower edge of the locked range.
/// Verifies the active slice can land at the leading edge
/// of the canvas (left side) without going negative.
#[test]
fn bin_to_locked_x_handles_active_at_lower_edge() {
    let n_bins = 1024;
    let full_bw = 250_000.0;
    let active_hz = 144_125_000.0; // active - bw/2 = axis_min
    let axis_min = 144_000_000.0;
    let axis_max = 148_000_000.0;
    let w = 800.0;

    let x_first = bin_to_locked_x(0, n_bins, full_bw, active_hz, axis_min, axis_max, w);
    assert!(x_first.abs() < 0.1, "expected ~0.0, got {x_first}");
}

/// Degenerate input: zero-width axis. Helper must not divide
/// by zero; returning 0.0 is fine because the caller's
/// drawing code clips degenerate dimensions anyway.
#[test]
fn bin_to_locked_x_zero_span_returns_zero() {
    let x = bin_to_locked_x(
        100,
        1024,
        250_000.0,
        146_000_000.0,
        146_000_000.0,
        146_000_000.0,
        800.0,
    );
    assert_eq!(x, 0.0);
}

/// Single-bin input: avoid div-by-zero on `(n-1)` in the
/// projection. Returns the expected first-bin position
/// (active - bw/2).
#[test]
fn bin_to_locked_x_single_bin_does_not_panic() {
    let x = bin_to_locked_x(
        0,
        1,
        250_000.0,
        146_000_000.0,
        144_000_000.0,
        148_000_000.0,
        800.0,
    );
    // active - bw/2 = 145.875 MHz → x = 800 * (145.875M - 144M) / 4M = 375.0
    assert!((x - 375.0).abs() < 0.1, "expected ~375.0, got {x}");
}

/// The max-pool bucketing must match the waterfall's `downsample_to`
/// exactly (overlapping buckets via `.ceil()`), or the FFT trace and the
/// waterfall disagree on the final bin once the FFT is wider than
/// `MAX_DISPLAY_BINS`. 7 bins -> 3: ratio 2.333, buckets [0..3), [2..5),
/// [4..7). Without `.ceil()` the buckets would be [0..2), [2..4), [4..6),
/// dropping bins 6 (and the peak that lives there).
#[test]
fn max_pool_non_divisible_covers_all_bins() {
    let data = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0];
    let mut buf = Vec::new();
    max_pool_to(&data, &mut buf, 3);
    assert_eq!(buf.len(), 3);
    assert_eq!(buf[0], 3.0); // max(1, 2, 3)
    assert_eq!(buf[1], 5.0); // max(3, 4, 5)
    assert_eq!(buf[2], 7.0); // max(5, 6, 7) — final bin covered
}

/// A row under one horizontal line and clear of the text of the next:
/// the lines are 20 rows apart, and each has its level written in the
/// rows above it. Only the vertical lines cross it.
const GRID_ROWS: std::ops::Range<usize> = 105..106;
/// Rows that the frequency labels are written in, and that the level
/// labels at the left edge do not reach.
const FREQ_LABEL_ROWS: std::ops::Range<usize> = 4..8;

/// The columns that the grid has drawn on in `rows`, for a plot
/// `width` px wide that shows 1088.75 to 1091.25 MHz.
fn inked_columns(width: i32, rows: std::ops::Range<usize>) -> Vec<usize> {
    const HEIGHT: i32 = 160;
    const BYTES_PER_PIXEL: usize = 4;
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width, HEIGHT)
        .expect("create test surface");
    {
        let cr = cairo::Context::new(&surface).expect("create test context");
        FftPlotRenderer::draw_grid(
            &cr,
            f64::from(width),
            f64::from(HEIGHT),
            -100.0,
            0.0,
            -1_250_000.0,
            1_250_000.0,
            1_090_000_000.0,
        );
    }
    let stride = usize::try_from(surface.stride()).expect("stride fits");
    let columns = usize::try_from(width).expect("width fits");
    let data = surface.data().expect("read rendered pixels");
    let inked = |row: usize, column: usize| {
        data[row * stride + column * BYTES_PER_PIXEL..][..BYTES_PER_PIXEL]
            .iter()
            .any(|&byte| byte != 0)
    };
    (0..columns)
        .filter(|&column| rows.clone().any(|row| inked(row, column)))
        .collect()
}

/// The columns of the frequency labels' text, without the grid lines
/// that run through the same rows.
fn label_columns(width: i32) -> Vec<usize> {
    let lines = inked_columns(width, GRID_ROWS);
    inked_columns(width, FREQ_LABEL_ROWS)
        .into_iter()
        .filter(|column| !lines.contains(column))
        .collect()
}

/// The grid has a line at each of 1089.0, 1089.5 … 1091.0 MHz, on a
/// wide plot and on a narrow one (#1081).
#[test]
fn draw_grid_puts_a_line_at_each_grid_frequency() {
    assert_eq!(inked_columns(500, GRID_ROWS), [50, 150, 250, 350, 450]);
    assert_eq!(inked_columns(120, GRID_ROWS), [12, 36, 60, 84, 108]);
}

/// With 100 px to each line, every line has its label. With 24 px, a
/// label has room at every fifth line only, which is 1090 MHz in the
/// middle: the lines to its left stay bare.
#[test]
fn draw_grid_labels_the_lines_that_have_room() {
    const LABEL_STARTS_WITHIN: usize = 30;
    let wide = label_columns(500);
    for line in [50, 150, 250, 350, 450] {
        assert!(
            wide.iter()
                .any(|column| (line..line + LABEL_STARTS_WITHIN).contains(column)),
            "no label at column {line}: {wide:?}"
        );
    }

    let narrow = label_columns(120);
    assert!(
        narrow.first().is_some_and(|&column| column > 60),
        "{narrow:?}"
    );
}
