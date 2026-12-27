//! Fractional channel integration and local noise tracking in linear power.

use super::{DetectorError, ScannerChannel};

const REFERENCES_PER_SIDE: usize = 12;
const MIN_REFERENCES: usize = 4;
const GUARD_BINS: usize = 4; // first null of the four-term Blackman-Harris window
const ATTACK: u8 = 2;
const RELEASE: u8 = 3;
// Ratios of mean channel power to nearby spectral density, not IF squelch dB.
const OPEN_RATIO: f64 = 8.0;
const HOLD_RATIO: f64 = 4.0;
// At the open threshold even a noiseless carrier should need more
// power per bin than the window's far sidelobes (about -92 dB).
const MIN_REFERENCE_FRACTION: f64 = 1e-10;

/// Signed FFT bin centers run from -N/2 through N/2. An edge halfway
/// through a bin consumes that fraction of the bin's linear energy.
struct Edge {
    bin: usize,
    fraction: f64,
}

impl Edge {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn new(position: f64) -> Self {
        Self {
            bin: position as usize,
            fraction: position.fract(),
        }
    }

    fn integral(&self, prefix: &[f64]) -> f64 {
        let start = prefix[self.bin];
        start + self.fraction * (prefix[self.bin + 1] - start)
    }
}

#[derive(Default)]
struct Gate {
    noise: f64,
    candidate: bool,
    streak: u8,
}

impl Gate {
    fn update(&mut self, signal: f64, reference: f64) -> bool {
        // Follow broadband rises immediately, but smooth variance on the
        // way down. A momentary quiet reference must not open the gate.
        self.noise = reference.max(0.75 * self.noise + 0.25 * reference);
        let (ratio, frames) = if self.candidate {
            (HOLD_RATIO, RELEASE)
        } else {
            (OPEN_RATIO, ATTACK)
        };
        if (signal > self.noise * ratio) == self.candidate {
            self.streak = 0;
        } else {
            self.streak += 1;
            if self.streak == frames {
                self.candidate = !self.candidate;
                self.streak = 0;
            }
        }
        self.candidate
    }
}

pub(super) struct Band {
    low: Edge,
    high: Edge,
    width: f64,
    reference_width: usize,
    references: Vec<usize>,
    gate: Gate,
}

impl Band {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(super) fn new(
        channel: &ScannerChannel,
        index: usize,
        center: u64,
        rate: f64,
        len: u32,
    ) -> Result<Self, DetectorError> {
        // Subtract before converting so even large RF coordinates retain
        // the sign and exact integer-Hz offset.
        let distance = u32::try_from(channel.frequency_hz().abs_diff(center))
            .map_err(|_| DetectorError::UnsupportedChannel { index })?;
        if 2.0 * f64::from(distance) + channel.bandwidth > rate {
            return Err(DetectorError::UnsupportedChannel { index });
        }
        let offset = if channel.frequency_hz() < center {
            -f64::from(distance)
        } else {
            f64::from(distance)
        };
        let bins_per_hz = f64::from(len) / rate;
        let middle = f64::from(len) * 0.5 + 0.5 + offset * bins_per_hz;
        let width = channel.bandwidth * bins_per_hz;
        let low = middle - width * 0.5;
        let high = middle + width * 0.5;

        // Use independent strips outside the main lobe. At a capture edge
        // all reference strips may legitimately come from the same side.
        let reference_width = ((width / 4.0).ceil() as usize).max(8);
        let left = (low as usize).saturating_sub(GUARD_BINS);
        let right = high.ceil() as usize + GUARD_BINS;
        let mut references = Vec::with_capacity(REFERENCES_PER_SIDE * 2);
        for i in 0..REFERENCES_PER_SIDE {
            if let Some(start) = left.checked_sub((i + 1) * reference_width) {
                references.push(start);
            }
            let start = right + i * reference_width;
            if start + reference_width <= len as usize {
                references.push(start);
            }
        }
        if references.len() < MIN_REFERENCES {
            return Err(DetectorError::InsufficientReference { index });
        }
        Ok(Self {
            low: Edge::new(low),
            high: Edge::new(high),
            width,
            reference_width,
            references,
            gate: Gate::default(),
        })
    }

    pub(super) fn reset(&mut self) {
        self.gate = Gate::default();
    }

    #[allow(clippy::cast_precision_loss)]
    pub(super) fn update(&mut self, prefix: &[f64]) -> bool {
        let signal = (self.high.integral(prefix) - self.low.integral(prefix)) / self.width;
        // Median strip power is robust to a strong adjacent channel
        // occupying a few strips. select_nth_unstable_by is in-place.
        let mut scratch = [0.0; REFERENCES_PER_SIDE * 2];
        let powers = &mut scratch[..self.references.len()];
        for (power, &start) in powers.iter_mut().zip(&self.references) {
            *power = prefix[start + self.reference_width] - prefix[start];
        }
        // An adjacent call can occupy exactly half of the strips in
        // a narrow capture. Use the lower median in that case.
        let mid = (powers.len() - 1) / 2;
        let median = *powers.select_nth_unstable_by(mid, f64::total_cmp).1;
        let floor = prefix[prefix.len() - 2] * MIN_REFERENCE_FRACTION;
        let reference = (median / self.reference_width as f64).max(floor);
        self.gate.update(signal, reference)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_background_and_hysteresis_require_consecutive_frames() {
        let mut gate = Gate::default();
        assert!(!gate.update(6.0, 1.0));
        assert!(!gate.update(9.0, 1.0));
        assert!(gate.update(9.0, 1.0));
        assert!(gate.update(6.0, 1.0));
        assert!(gate.update(0.0, 1.0));
        assert!(gate.update(6.0, 1.0));
        assert!(gate.update(20.0, 20.0));
        assert!(gate.update(20.0, 20.0));
        assert!(!gate.update(20.0, 20.0));
    }
}
