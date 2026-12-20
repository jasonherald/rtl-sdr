//! Hermetic WEFAX geometry integration test. No external fixtures so CI
//! stays self-contained: a synthetic white tone through the free-running
//! decoder must yield the expected line count and full-width scanlines,
//! pinning the pixel-clock geometry against regressions.

// Test harness: relax the workspace-pedantic numeric-cast lints — the
// synthetic-audio generation and the line-count assertion use plain casts.
#![allow(
    clippy::unwrap_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_lossless
)]

use sdr_dsp::wefax::{
    PIXELS_PER_LINE, SUBCARRIER_BLACK_HZ, SUBCARRIER_WHITE_HZ, WefaxDecoder, WefaxLine,
};

/// Free-running decode of N seconds of white tone yields ≈ 2·N lines of
/// full width — locks the pixel-clock geometry against regressions.
#[test]
fn free_running_line_geometry() {
    let sr = 24_000u32;
    let mut dec = WefaxDecoder::new_free_running(sr);
    let secs = 10;
    let n = sr as usize * secs;
    let audio: Vec<f32> = (0..n)
        .map(|i| (2.0 * std::f64::consts::PI * 2300.0 * i as f64 / sr as f64).sin() as f32)
        .collect();
    let mut out = vec![WefaxLine::default(); 64];
    let mut lines = 0usize;
    for c in audio.chunks(8192) {
        lines += dec.process(c, &mut out).unwrap();
    }
    let expected = 2 * secs; // 120 lpm
    assert!(
        (lines as i64 - expected as i64).abs() <= 1,
        "≈{expected} lines, got {lines}"
    );
    let bright = out[0].pixels.iter().filter(|&&p| p > 200).count();
    assert!(
        bright > PIXELS_PER_LINE / 2,
        "white tone fills the scanline, got {bright} bright of {PIXELS_PER_LINE}"
    );
}

/// Five samples per pixel. Adding or removing one sample per transmitted
/// line gives a known drift of ±0.2 pixels/line, close to the Boston case.
const NOMINAL_LINE: usize = PIXELS_PER_LINE * 5;
const RATE: u32 = (2 * NOMINAL_LINE) as u32;
const PREAMBLE_LINES: usize = 60;
const CHART_LINES: usize = 760;

/// Generate continuous FM with a white phasing pulse, then a repeatable
/// dark vertical stripe on white. Stream one transmitter line at a time.
fn stripe_locations(period: usize) -> Vec<usize> {
    let mut decoder = WefaxDecoder::new(RATE).unwrap();
    let mut out = [WefaxLine::default(), WefaxLine::default()];
    let mut audio = vec![0.0; period];
    let mut phase = 0.0_f64;
    let mut columns = Vec::new();
    for line in 0..PREAMBLE_LINES + CHART_LINES {
        for (sample, value) in audio.iter_mut().enumerate() {
            let col = sample * PIXELS_PER_LINE / period;
            let white = if line < PREAMBLE_LINES {
                (300..300 + PIXELS_PER_LINE / 20).contains(&col)
            } else {
                !(900..1000).contains(&col)
            };
            let frequency = if white {
                SUBCARRIER_WHITE_HZ
            } else {
                SUBCARRIER_BLACK_HZ
            };
            phase += std::f64::consts::TAU * frequency / f64::from(RATE);
            *value = phase.sin() as f32;
        }
        let produced = decoder.process(&audio, &mut out).unwrap();
        // Allow time to confirm the end of phasing and settle on the chart.
        if line >= PREAMBLE_LINES + 20 {
            for row in &out[..produced] {
                let edge = row
                    .pixels
                    .iter()
                    .position(|&px| px < 90)
                    .expect("chart stripe");
                columns.push(edge);
            }
        }
    }
    columns
}

#[test]
fn synced_chart_stays_upright_for_both_clock_error_directions() {
    for period in [NOMINAL_LINE - 1, NOMINAL_LINE + 1] {
        let columns = stripe_locations(period);
        assert!(columns.len().abs_diff(CHART_LINES - 20) <= 1);
        let left = *columns.iter().min().unwrap();
        let right = *columns.iter().max().unwrap();
        // A nominal clock would let this stripe wander by 148 pixels.
        assert!((570..630).contains(&left), "unexpected edge {left}");
        assert!(
            right - left <= 5,
            "period {period}, stripe moved from {left} to {right}"
        );
    }
}
