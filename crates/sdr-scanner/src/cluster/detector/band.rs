//! Fractional channel integration and local noise tracking in linear power.

use super::{DetectorError, ScannerChannel};
use sdr_types::{DemodMode, NFM_MAX_BANDWIDTH, NFM_MIN_BANDWIDTH};

const MAX_BIN_HZ: f64 = 250.0;
const MIN_CHANNEL_BINS: f64 = 12.0;
const MAX_FFT: u32 = 131_072;
const STRIP_BINS: usize = 8;

const REFERENCES_PER_SIDE: usize = 12;
const MIN_REFERENCES: usize = 4;
const GUARD_BINS: usize = 4; // first null of the four-term Blackman-Harris window
const ATTACK: u8 = 2;
const RELEASE: u8 = 3;
// A nomination already present at the start of a window has no known
// leading edge. Require consecutive quiet looks before the attack.
const QUIET_LOOKS: u8 = 3;
// Ratios of mean channel power to nearby spectral density, not IF squelch dB.
const OPEN_RATIO: f64 = 8.0;
const HOLD_RATIO: f64 = 4.0;
// At the open threshold even a noiseless carrier should need more
// power per bin than the window's far sidelobes (about -92 dB).
const MIN_REFERENCE_FRACTION: f64 = 1e-10;
const SIDELOBE_BINS: usize = 32;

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
    quiet: u8,
    onset: bool,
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
        self.onset = false;
        if (signal > self.noise * ratio) == self.candidate {
            if !self.candidate {
                self.quiet = if signal > self.noise * HOLD_RATIO {
                    0
                } else if self.streak == 0 {
                    self.quiet.saturating_add(1)
                } else {
                    1 // First quiet look after an interrupted attack.
                };
            }
            self.streak = 0;
        } else {
            self.streak += 1;
            if self.streak == frames {
                self.candidate = !self.candidate;
                self.onset = self.candidate && self.quiet >= QUIET_LOOKS;
                self.quiet = 0;
                self.streak = 0;
            }
        }
        self.candidate
    }
}

/// RF geometry checked once before sizing the FFT or computing bin indices.
struct Passband {
    index: usize,
    offset: f64,
    bandwidth: f64,
}

impl Passband {
    fn new(
        channel: &ScannerChannel,
        index: usize,
        center: u64,
        rate: f64,
    ) -> Result<Self, DetectorError> {
        let error = DetectorError::UnsupportedChannel { index };
        // Subtract before converting so large RF coordinates retain the
        // exact integer-Hz offset. All supported rates fit comfortably in u32.
        let Ok(distance) = u32::try_from(channel.frequency_hz().abs_diff(center)) else {
            return Err(error);
        };
        let bandwidth = channel.bandwidth;
        if channel.demod_mode != DemodMode::Nfm
            || !(NFM_MIN_BANDWIDTH..=NFM_MAX_BANDWIDTH).contains(&bandwidth)
            || 2.0 * f64::from(distance) + bandwidth > rate
        {
            return Err(error);
        }
        let offset = if channel.frequency_hz() < center {
            -f64::from(distance)
        } else {
            f64::from(distance)
        };
        Ok(Self {
            index,
            offset,
            bandwidth,
        })
    }

    fn bins(&self, len: u32, rate: f64) -> (f64, f64) {
        let bins_per_hz = f64::from(len) / rate;
        let middle = f64::from(len) * 0.5 + 0.5 + self.offset * bins_per_hz;
        let half = self.bandwidth * bins_per_hz * 0.5;
        (middle - half, middle + half)
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn plan(
    channels: &[ScannerChannel],
    indices: &[usize],
    center: u64,
    rate: f64,
) -> Result<(u32, Vec<Band>), DetectorError> {
    if indices.is_empty() || !indices.windows(2).all(|pair| pair[0] < pair[1]) {
        return Err(DetectorError::InvalidMembership);
    }
    if !rate.is_finite() || rate <= 0.0 || rate > MAX_BIN_HZ * f64::from(MAX_FFT) {
        return Err(DetectorError::UnsupportedRate);
    }
    let mut bin_hz = MAX_BIN_HZ;
    let mut passbands = Vec::with_capacity(indices.len());
    for &index in indices {
        let ch = channels
            .get(index)
            .ok_or(DetectorError::InvalidMembership)?;
        let passband = Passband::new(ch, index, center, rate)?;
        bin_hz = bin_hz.min(passband.bandwidth / MIN_CHANNEL_BINS);
        passbands.push(passband);
    }
    let bins = (rate / bin_hz).ceil();
    if bins > f64::from(MAX_FFT) {
        return Err(DetectorError::UnsupportedRate);
    }
    let len = (bins as u32).max(64).next_power_of_two();
    let strips = unoccupied_strips(&passbands, len, rate);
    let bands = passbands
        .iter()
        .map(|passband| {
            let (low, high) = passband.bins(len, rate);
            Band::new(passband.index, low, high, &strips)
        })
        .collect::<Result<_, _>>()?;
    Ok((len, bands))
}

/// Find full strips of unused spectrum once for the entire tuned window.
/// Reserve a guard around every passband, even when the channel is quiet.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn unoccupied_strips(passbands: &[Passband], len: u32, rate: f64) -> Vec<usize> {
    let mut free = vec![true; len as usize];
    for passband in passbands {
        let (low, high) = passband.bins(len, rate);
        let first = (low as usize).saturating_sub(GUARD_BINS);
        let end = (high.ceil() as usize + GUARD_BINS).min(free.len());
        free[first..end].fill(false);
    }
    free.as_chunks::<STRIP_BINS>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, bins)| bins.iter().all(|&available| available))
        .map(|(i, _)| i * STRIP_BINS)
        .collect()
}

pub(super) struct Band {
    low: Edge,
    high: Edge,
    width: f64,
    references: Vec<usize>,
    gate: Gate,
}

impl Band {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn new(index: usize, low: f64, high: f64, strips: &[usize]) -> Result<Self, DetectorError> {
        let split = strips.partition_point(|&start| start < low as usize);
        let first = split.saturating_sub(REFERENCES_PER_SIDE);
        let end = (split + REFERENCES_PER_SIDE).min(strips.len());
        let width = high - low;
        // Do not borrow noise from the other end of a busy receiver window.
        let reach = ((width * 6.0) as usize).max(STRIP_BINS * REFERENCES_PER_SIDE);
        let left = (low as usize).saturating_sub(reach);
        let right = high.ceil() as usize + reach;
        let references: Vec<_> = strips[first..end]
            .iter()
            .copied()
            .filter(|start| (left..right).contains(start))
            .collect();
        if references.len() < MIN_REFERENCES {
            return Err(DetectorError::InsufficientReference { index });
        }
        Ok(Self {
            low: Edge::new(low),
            high: Edge::new(high),
            width,
            references,
            gate: Gate::default(),
        })
    }

    pub(super) fn onset(&self) -> bool {
        self.gate.onset
    }

    // A candidate can linger for RELEASE frames after its power falls.
    // Those frames are not evidence for a faster confirmation.
    pub(super) fn sustained(&self) -> bool {
        self.gate.candidate && self.gate.streak == 0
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
            *power = prefix[start + STRIP_BINS] - prefix[start];
        }
        // An adjacent call can occupy exactly half of the strips in
        // a narrow capture. Use the lower median in that case.
        let mid = (powers.len() - 1) / 2;
        let median = *powers.select_nth_unstable_by(mid, f64::total_cmp).1;
        // A strong carrier only raises the sidelobe floor nearby. The
        // much smaller whole-transform term protects against roundoff.
        let left = self.low.bin.saturating_sub(SIDELOBE_BINS);
        let right = (self.high.bin + SIDELOBE_BINS + 1).min(prefix.len() - 1);
        let floor = (prefix[right] - prefix[left]) * MIN_REFERENCE_FRACTION
            + prefix[prefix.len() - 2] * 1e-13;
        let reference = (median / STRIP_BINS as f64).max(floor);
        self.gate.update(signal, reference)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onset_needs_uninterrupted_quiet_before_the_attack() {
        for (prior, expected) in [
            (&[][..], false),
            (&[0.0, 0.0], false),
            (&[0.0, 0.0, 9.0, 0.0], false),
            (&[0.0, 0.0, 7.0, 0.0], false),
            (&[0.0, 0.0, 0.0], true),
        ] {
            let mut gate = Gate::default();
            for &power in prior {
                assert!(!gate.update(power, 1.0));
            }
            assert!(!gate.update(9.0, 1.0));
            assert!(gate.update(9.0, 1.0));
            assert_eq!(gate.onset, expected);
            assert!(gate.update(9.0, 1.0));
            assert!(!gate.onset, "only the rising edge qualifies");
        }
    }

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
