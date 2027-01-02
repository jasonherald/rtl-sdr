//! Fractional channel integration and local noise tracking in linear power.

use super::{DetectorError, ScannerChannel};
use sdr_types::{DemodMode, NFM_MAX_BANDWIDTH, NFM_MIN_BANDWIDTH};

mod contrast;
use contrast::{Contrast, packed_channels};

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
// A call starting in the tapered tail of a window can leave a weak,
// unlocalized spectrum. Both localized attack frames must exceed that
// one look by 40 dB in power before we trust the preceding quiet.
const PARTIAL_RISE: f64 = 10_000.0;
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
    partial_power: Option<f64>,
    onset: bool,
}

impl Gate {
    fn track_leading_edge(&mut self, signal: f64, localized: bool, attacking: bool) {
        if attacking {
            self.partial_power = self
                .partial_power
                .filter(|power| signal > power * PARTIAL_RISE);
            return;
        }
        let raised = signal > self.noise * HOLD_RATIO;
        // Only an isolated rejection directly between established quiet
        // and an uninterrupted attack qualifies. It never counts as quiet.
        self.partial_power =
            (!localized && raised && self.streak == 0 && self.quiet >= QUIET_LOOKS)
                .then_some(signal);
        self.quiet = if raised {
            0
        } else if self.streak == 0 {
            self.quiet.saturating_add(1)
        } else {
            1 // First quiet look after an interrupted attack.
        };
    }

    fn update(&mut self, signal: f64, reference: f64, localized: bool) -> bool {
        // Follow broadband rises immediately, but smooth variance on the
        // way down. A momentary quiet reference must not open the gate.
        self.noise = reference.max(0.75 * self.noise + 0.25 * reference);
        let (ratio, frames) = if self.candidate {
            (HOLD_RATIO, RELEASE)
        } else {
            (OPEN_RATIO, ATTACK)
        };
        self.onset = false;
        let above = localized && signal > self.noise * ratio;
        if !self.candidate {
            self.track_leading_edge(signal, localized, above);
        }
        if above == self.candidate {
            self.streak = 0;
        } else {
            self.streak += 1;
            if self.streak == frames {
                self.candidate = !self.candidate;
                self.onset =
                    self.candidate && (self.quiet >= QUIET_LOOKS || self.partial_power.is_some());
                self.partial_power = None;
                self.quiet = 0;
                self.streak = 0;
            }
        }
        self.candidate
    }

    /// Whether nothing but the background is in a look that [`Self::update`]
    /// has just had. A call that is too weak for the gate can still pass.
    fn is_quiet(&self, signal: f64) -> bool {
        signal <= self.noise * HOLD_RATIO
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
    span_hz: Option<u32>,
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
    let strips = unoccupied_strips(&passbands, len, rate, span_hz);
    let packed = packed_channels(&passbands, f64::from(len) / rate);
    let bands = passbands
        .iter()
        .zip(packed)
        .map(|(passband, packed)| {
            let (low, high) = passband.bins(len, rate);
            let contrast = packed.then(|| Contrast::new(low, high, f64::from(len) + 0.5));
            Band::new(passband.index, low, high, &strips, contrast)
        })
        .collect::<Result<_, _>>()?;
    Ok((len, bands))
}

/// Find full strips of unused spectrum once for the entire tuned window.
/// Reserve a guard around every passband, even when the channel is quiet.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn unoccupied_strips(
    passbands: &[Passband],
    len: u32,
    rate: f64,
    span_hz: Option<u32>,
) -> Vec<usize> {
    let mut free = vec![true; len as usize];
    if let Some(span) = span_hz {
        // The DC bin extends half a bin either side of N/2. Round
        // inward so even a partial bin in an edge guard excludes its
        // entire strip. The FFT and gate still run at the true IQ rate.
        let middle = 0.5 * f64::from(len) + 0.5;
        let half = 0.5 * f64::from(span).min(rate) * f64::from(len) / rate;
        let first = (middle - half).ceil() as usize;
        let end = (middle + half).floor() as usize;
        free[..first].fill(false);
        free[end..].fill(false);
    }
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
    contrast: Option<Contrast>,
    gate: Gate,
    /// The power between the edges in the last look, if it was quiet.
    quiet_power: Option<f64>,
}

impl Band {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn new(
        index: usize,
        low: f64,
        high: f64,
        strips: &[usize],
        contrast: Option<Contrast>,
    ) -> Result<Self, DetectorError> {
        let split = strips.partition_point(|&start| start < low as usize);
        let first = split.saturating_sub(REFERENCES_PER_SIDE);
        let end = (split + REFERENCES_PER_SIDE).min(strips.len());
        let width = high - low;
        // Prefer nearby unoccupied strips, as required on sparse windows.
        let reach = ((width * 6.0) as usize).max(STRIP_BINS * REFERENCES_PER_SIDE);
        let left = (low as usize).saturating_sub(reach);
        let right = high.ceil() as usize + reach;
        let mut references: Vec<_> = strips[first..end]
            .iter()
            .copied()
            .filter(|start| (left..right).contains(start))
            .collect();
        if references.len() < MIN_REFERENCES {
            // Only bridge a dense run when there is measured
            // background on BOTH sides. Every strip still excludes every
            // planned passband, including the target and its neighbors.
            let per_side = (split - first).min(end - split);
            if contrast.is_none() || per_side < MIN_REFERENCES {
                return Err(DetectorError::InsufficientReference { index });
            }
            references = strips[split - per_side..split + per_side].to_vec();
        }
        Ok(Self {
            low: Edge::new(low),
            high: Edge::new(high),
            width,
            references,
            contrast,
            gate: Gate::default(),
            quiet_power: None,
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

    pub(super) fn quiet_power(&self) -> Option<f64> {
        self.quiet_power
    }

    /// Whether the passband has any of the bin `middle`, which is 0 Hz, in it.
    pub(super) fn covers(&self, middle: usize) -> bool {
        let within =
            self.high.bin > middle || (self.high.bin == middle && self.high.fraction > 0.0);
        self.low.bin <= middle && within
    }

    pub(super) fn reset(&mut self) {
        self.gate = Gate::default();
        self.quiet_power = None;
    }

    #[allow(clippy::cast_precision_loss)]
    pub(super) fn update(&mut self, prefix: &[f64]) -> bool {
        let low = self.low.integral(prefix);
        let high = self.high.integral(prefix);
        let localized = self
            .contrast
            .as_ref()
            .is_none_or(|c| c.accepts(prefix, low, high));
        let signal = (high - low) / self.width;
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
        let candidate = self.gate.update(signal, reference, localized);
        self.quiet_power = self.gate.is_quiet(signal).then_some(high - low);
        candidate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn even_a_fractional_guard_bin_excludes_the_whole_noise_strip() {
        // 250 Hz bins, with the lowest edge of the strip at bin 24
        // exactly 26,125 Hz below DC. The strip at 224 ends 25,875 Hz above.
        let available = |span| unoccupied_strips(&[], 256, 64_000.0, Some(span));
        assert!(available(52_250).contains(&24));
        assert!(!available(52_249).contains(&24));
        assert!(available(51_750).contains(&224));
        assert!(!available(51_749).contains(&224));
    }

    #[test]
    fn a_passband_that_ends_at_0_hz_does_not_cover_it() {
        const MIDDLE: usize = 512;
        let covers = |low, high| {
            let strips = [400, 408, 416, 424];
            let band = Band::new(0, low, high, &strips, None).expect("local references");
            band.covers(MIDDLE)
        };
        // 12.5 kHz at 250 Hz per bin: below 0 Hz, with a part of its bin,
        // and above it.
        assert!(!covers(462.0, 512.0));
        assert!(covers(462.25, 512.25));
        assert!(covers(512.0, 562.0));
        assert!(!covers(513.0, 563.0));
    }

    #[test]
    fn symmetric_fallback_requires_measured_strips_on_both_sides() {
        // The nearest strips are beyond six channel widths. Test the
        // minimum on each side separately from the ordinary local path.
        let strips = [0, 8, 16, 24, 700, 708, 716, 724];
        let plan = |refs: &[usize], packed: bool| {
            Band::new(
                7,
                300.0,
                340.0,
                refs,
                packed.then(|| Contrast::new(300.0, 340.0, 1024.5)),
            )
        };
        for refs in [&strips[1..], &strips[..7]] {
            assert!(matches!(
                plan(refs, true),
                Err(DetectorError::InsufficientReference { index: 7 })
            ));
        }
        assert!(plan(&strips, false).is_err());
        assert_eq!(plan(&strips, true).expect("bracketed").references, strips);
    }

    #[test]
    fn a_rejected_edge_is_not_quiet_history_for_fast_confirmation() {
        let mut band = Band::new(
            0,
            40.0,
            80.0,
            &[0, 8, 16, 24],
            Some(Contrast::new(40.0, 80.0, 118.5)),
        )
        .expect("local references");
        let mut prefix = [0.0; 120];
        // All the energy is at the low edge, then moves to the center.
        prefix[40..].fill(1.0);
        prefix[41..].fill(2.0);
        for _ in 0..5 {
            assert!(!band.update(&prefix));
        }
        prefix[40..61].fill(0.0);
        assert!(!band.update(&prefix));
        assert!(band.update(&prefix));
        assert!(!band.onset());
    }

    #[test]
    fn only_a_single_weak_transition_after_quiet_can_precede_fast_confirmation() {
        let edge = (10.0, false);
        let quiet = (0.0, true);
        let threshold = edge.0 * PARTIAL_RISE;
        let strong = threshold * 2.0;
        let attack = (strong, true);
        for (prior, first, second, expected) in [
            (&[quiet, quiet, quiet, edge][..], strong, strong, true),
            (&[quiet, quiet, edge], strong, strong, false),
            (&[quiet, quiet, quiet, edge], threshold, strong, false),
            (&[quiet, quiet, quiet, edge], strong, threshold, false),
            (&[quiet, quiet, quiet, edge, edge], strong, strong, false),
            (&[quiet, quiet, quiet, edge, quiet], strong, strong, false),
            (&[quiet, quiet, quiet, attack, edge], strong, strong, false),
        ] {
            let mut gate = Gate::default();
            for &(signal, localized) in prior {
                assert!(!gate.update(signal, 1.0, localized));
            }
            assert!(!gate.update(first, 1.0, true));
            assert!(gate.update(second, 1.0, true));
            assert_eq!(gate.onset, expected, "{prior:?} then {first}, {second}");
            assert!(gate.update(strong, 1.0, true));
            assert!(!gate.onset);
        }
    }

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
                assert!(!gate.update(power, 1.0, true));
            }
            assert!(!gate.update(9.0, 1.0, true));
            assert!(gate.update(9.0, 1.0, true));
            assert_eq!(gate.onset, expected);
            assert!(gate.update(9.0, 1.0, true));
            assert!(!gate.onset, "only the rising edge qualifies");
        }
    }

    #[test]
    fn changing_background_and_hysteresis_require_consecutive_frames() {
        let mut gate = Gate::default();
        assert!(!gate.update(6.0, 1.0, true));
        assert!(!gate.update(9.0, 1.0, true));
        assert!(gate.update(9.0, 1.0, true));
        assert!(gate.update(6.0, 1.0, true));
        assert!(gate.update(0.0, 1.0, true));
        assert!(gate.update(6.0, 1.0, true));
        assert!(gate.update(20.0, 20.0, true));
        assert!(gate.update(20.0, 20.0, true));
        assert!(!gate.update(20.0, 20.0, true));
    }
}
