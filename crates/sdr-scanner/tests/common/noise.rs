//! Repeatable noise, with the same power at every sample rate.
use sdr_types::Complex;

pub struct Noise {
    seed: u32,
    peak: f32,
}

impl Noise {
    pub fn new(peak: f32) -> Self {
        Self { seed: 1, peak }
    }

    fn component(&mut self) -> f32 {
        self.seed = self
            .seed
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        let [a, b, ..] = self.seed.to_be_bytes();
        f32::from(i16::from_be_bytes([a, b])) / 32_768.0 * self.peak
    }

    pub fn sample(&mut self) -> Complex {
        Complex::new(self.component(), self.component())
    }
}
