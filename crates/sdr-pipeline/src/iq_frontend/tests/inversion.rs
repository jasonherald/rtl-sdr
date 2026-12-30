//! Invert IQ turns the display and the processed output around together
//! (#1070).
use super::*;

/// With 1 kHz per bin, a tone in kilohertz is on a bin of both spectra.
const HZ_PER_BIN: f64 = 1_000.0;
const DISPLAY_BINS: usize = 1024;
const DECIMATION: u32 = 4;
/// The bins that are left of the display's span after the decimation.
const OUTPUT_BINS: usize = DISPLAY_BINS / DECIMATION as usize;
/// Four display frames: the decimator's start-up is over in the last one.
const INPUT_LEN: usize = 4 * DISPLAY_BINS;
/// The tone: 100 kHz above the centre.
const TONE_BIN: i32 = 100;

fn frontend(bins: usize, decimation: u32) -> IqFrontend {
    IqFrontend::new(
        bins as f64 * HZ_PER_BIN,
        decimation,
        bins,
        FftWindow::Nuttall,
        false,
    )
    .expect("valid frontend")
}

fn tone(len: usize) -> Vec<Complex> {
    (0..len)
        .map(|i| {
            let turns = (i as i32 * TONE_BIN).rem_euclid(DISPLAY_BINS as i32);
            let (sin, cos) = (2.0 * PI * turns as f32 / DISPLAY_BINS as f32).sin_cos();
            Complex::new(cos, sin)
        })
        .collect()
}

/// The strongest bin of a display frame, counted from the centre.
fn peak(spectrum: &[f32]) -> i32 {
    let (bin, _) = spectrum
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .expect("a spectrum has bins");
    bin as i32 - (spectrum.len() / 2) as i32
}

/// Where the tone is in the display and in the processed output.
fn tone_in_both(invert: bool) -> (i32, i32) {
    let mut fe = frontend(DISPLAY_BINS, DECIMATION);
    fe.set_invert_iq(invert);
    let mut output = vec![Complex::default(); INPUT_LEN];
    let mut display = vec![0.0; DISPLAY_BINS];
    let (count, ready) = fe
        .process(&tone(INPUT_LEN), &mut output, &mut display)
        .expect("IQ");
    assert!(ready);

    let settled = &output[count - OUTPUT_BINS..count];
    let mut received = vec![0.0; OUTPUT_BINS];
    let (_, ready) = frontend(OUTPUT_BINS, 1)
        .process(
            settled,
            &mut [Complex::default(); OUTPUT_BINS],
            &mut received,
        )
        .expect("IQ");
    assert!(ready);
    (peak(&display), peak(&received))
}

#[test]
fn inverted_fft_and_demod_path_agree_on_tone_frequency() {
    assert_eq!(tone_in_both(true), (-TONE_BIN, -TONE_BIN));
}

#[test]
fn uninverted_fft_and_demod_path_agree_on_tone_frequency() {
    assert_eq!(tone_in_both(false), (TONE_BIN, TONE_BIN));
}

/// Whether the second half of a display frame completes it, when this
/// inversion setting arrives between the halves.
fn half_frame_survives(setting: bool) -> bool {
    let mut fe = frontend(DISPLAY_BINS, 1);
    let mut output = vec![Complex::default(); DISPLAY_BINS];
    let mut display = vec![0.0; DISPLAY_BINS];
    let half = tone(DISPLAY_BINS / 2);
    let (_, ready) = fe.process(&half, &mut output, &mut display).expect("IQ");
    assert!(!ready);
    fe.set_invert_iq(setting);
    fe.process(&half, &mut output, &mut display).expect("IQ").1
}

/// Samples from before and after the change must not share one frame. The
/// same setting again, as at every start, leaves the frame alone.
#[test]
fn only_a_changed_inversion_discards_a_partly_filled_fft_frame() {
    assert!(!half_frame_survives(true));
    assert!(half_frame_survives(false));
}
