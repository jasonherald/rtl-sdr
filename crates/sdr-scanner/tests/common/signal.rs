//! Parts of a synthetic capture, shared by the replays that build their own.
use sdr_types::Complex;

/// A carrier of amplitude 1 at a phase in radians.
#[allow(clippy::cast_possible_truncation, reason = "unit amplitude IQ")]
pub fn carrier(phase: f64) -> Complex {
    let (q, i) = phase.sin_cos();
    Complex::new(i as f32, q as f32)
}
