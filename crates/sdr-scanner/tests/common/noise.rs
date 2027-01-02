//! Repeatable noise, with the same power at every sample rate.
use sdr_types::Complex;

/// A linear congruential generator over all 32 bits.
const MULTIPLIER: u32 = 1_664_525;
const INCREMENT: u32 = 1_013_904_223;
/// The upper 16 bits are the sample, as a signed number.
const FULL_SCALE: f32 = 32_768.0;

pub struct Noise {
    seed: u32,
    peak: f32,
}

impl Noise {
    pub fn new(peak: f32) -> Self {
        Self { seed: 1, peak }
    }

    fn component(&mut self) -> f32 {
        self.seed = self.seed.wrapping_mul(MULTIPLIER).wrapping_add(INCREMENT);
        let [a, b, ..] = self.seed.to_be_bytes();
        f32::from(i16::from_be_bytes([a, b])) / FULL_SCALE * self.peak
    }

    pub fn sample(&mut self) -> Complex {
        Complex::new(self.component(), self.component())
    }
}
