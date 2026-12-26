//! Decoder settings and display geometry shared by live NFM and WAV replay.

use crate::sstv_image::SstvImageHandle;
use slowrx::{SstvDecoder, SstvMode};

/// Use the last confirmed VIS mode to recover lost headers when available.
/// Analytic demodulation avoids diagonal cross-hatching in dark areas (slowrx #71).
///
/// # Errors
///
/// Returns the decoder error if the audio sample rate is unsupported.
pub fn new_decoder(rate_hz: u32, fallback: Option<SstvMode>) -> slowrx::Result<SstvDecoder> {
    let mut decoder = SstvDecoder::new(rate_hz)?;
    decoder.set_fallback_mode(fallback);
    decoder.set_analytic_demod(true);
    Ok(decoder)
}

/// Robot 12 and 8 B/W display each received line twice. All other modes
/// use one display row per decoded line.
pub fn write_decoded_line(
    handle: &SstvImageHandle,
    mode: SstvMode,
    line_index: u32,
    pixels: &[[u8; 3]],
) {
    let spec = slowrx::for_mode(mode);
    if line_index >= spec.image_lines {
        return;
    }
    let line_height = spec.line_height.max(1);
    let height = spec.image_lines * line_height;
    for row in line_index * line_height..(line_index + 1) * line_height {
        handle.write_line(row, spec.line_pixels, height, pixels);
    }
}
