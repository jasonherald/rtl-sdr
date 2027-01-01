use std::time::Duration;

use sdr_types::DspError;

/// The rate of the samples that a [`super::PowerSquelch`] is given: finite
/// and above zero.
///
/// A type of its own, so that a rate is refused where it comes in, and a
/// caller that has one can apply it later without a way to fail.
#[derive(Debug, Clone, Copy)]
pub struct SampleRate(f64);

impl SampleRate {
    /// # Errors
    ///
    /// Returns `DspError::InvalidParameter` when `hz` is non-finite or
    /// non-positive.
    pub fn new(hz: f64) -> Result<Self, DspError> {
        if !hz.is_finite() || hz <= 0.0 {
            return Err(DspError::InvalidParameter(format!(
                "sample rate must be finite and > 0, got {hz}"
            )));
        }
        Ok(Self(hz))
    }

    /// How long `samples` last. More than `u32` holds is more than any block
    /// has, and longer than what the callers tell apart.
    pub(super) fn duration_of(self, samples: usize) -> Duration {
        let samples = f64::from(u32::try_from(samples).unwrap_or(u32::MAX));
        Duration::try_from_secs_f64(samples / self.0).unwrap_or(Duration::MAX)
    }

    pub(super) fn is_same(self, other: Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}
