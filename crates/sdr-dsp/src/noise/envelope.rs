//! What the envelope of a stretch of samples tells: how loud it is, and
//! whether there is a carrier in it.

use rustfft::num_complex::Complex as RustFftComplex;
use sdr_types::Complex;

/// The fewest samples that show the phase as well as the amplitude.
pub(super) const MIN_WINDOW_SAMPLES: usize = 50;

/// 10 dB, as much as a signal needs to open the gate. Noise alone has 5.6 dB.
const CARRIER_OVER_RESIDUAL: f64 = 10.0;

/// Sums over the samples of one window or, with [`Self::add`], of several.
#[derive(Default)]
pub(super) struct Envelope {
    samples: f64,
    sum: f64,
    squares: f64,
    /// Of the magnitudes of pairs of samples, and how much of it is left when
    /// the pairs are added with their phases.
    products: f64,
    coherent: f64,
}

impl Envelope {
    pub(super) fn measure(input: &[Complex]) -> Self {
        let (first, second) = input.split_at(input.len() / 2);
        let mut envelope = Self::default();
        let mut correlation = RustFftComplex::<f64>::default();
        // A fixed lag gives an AM carrier the same phase advance across
        // every pair, even off center. Use half a window to avoid mistaking
        // correlation between adjacent filtered noise samples for a carrier.
        for (&a, &b) in first.iter().zip(second) {
            let x = f64::from(a.amplitude());
            let y = f64::from(b.amplitude());
            envelope.samples += 2.0;
            envelope.sum += x + y;
            envelope.squares += x * x + y * y;
            envelope.products += x * y;
            let pair = a.conj() * b;
            correlation.re += f64::from(pair.re);
            correlation.im += f64::from(pair.im);
        }
        envelope.coherent = correlation.norm();
        envelope
    }

    /// The phase may differ from window to window, so only what is coherent
    /// within each of them adds up.
    pub(super) fn add(&mut self, other: &Self) {
        self.samples += other.samples;
        self.sum += other.sum;
        self.squares += other.squares;
        self.products += other.products;
        self.coherent += other.coherent;
    }

    pub(super) fn is_empty(&self) -> bool {
        self.samples < 1.0
    }

    /// A steady FM envelope or a coherent AM carrier. Without one, all of the
    /// power is noise, or a signal that looks like it, such as speech in SSB.
    /// [`super::PowerSquelch::set_carrier_expected`] lists what else does.
    pub(super) fn has_carrier(&self) -> bool {
        self.power() > CARRIER_OVER_RESIDUAL * self.residual()
    }

    /// The amplitude of the background. With a carrier, only the residual
    /// variation is evidence of it. For noise, it is the mean amplitude as
    /// usual.
    pub(super) fn background(&self) -> f64 {
        if self.has_carrier() {
            self.residual().sqrt()
        } else {
            self.mean()
        }
    }

    fn mean(&self) -> f64 {
        self.sum / self.samples
    }

    fn power(&self) -> f64 {
        self.mean() * self.mean()
    }

    /// The part of the power that neither a steady envelope nor a coherent
    /// carrier explains.
    fn residual(&self) -> f64 {
        let variance = (self.squares / self.samples - self.power()).max(0.0);
        // Normalize by the sum of pair magnitudes so the modulation
        // itself doesn't count as noise. Coherent pairs add in phase.
        let coherence = if self.products > 0.0 {
            (self.coherent / self.products).min(1.0)
        } else {
            0.0
        };
        variance.min(self.power() * (1.0 - coherence))
    }
}

/// Pools reads that are too short to be a window of their own.
pub(super) struct WindowPool {
    pending: [Complex; MIN_WINDOW_SAMPLES],
    len: usize,
}

impl WindowPool {
    pub(super) fn new() -> Self {
        Self {
            pending: [Complex::default(); MIN_WINDOW_SAMPLES],
            len: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        self.len = 0;
    }

    /// The envelope of the window that this read completes: at most one.
    pub(super) fn read(&mut self, input: &[Complex]) -> Option<Envelope> {
        if input.len() >= MIN_WINDOW_SAMPLES {
            self.len = 0;
            return Some(Envelope::measure(input));
        }
        let (fill, rest) = input.split_at(input.len().min(MIN_WINDOW_SAMPLES - self.len));
        self.pending[self.len..self.len + fill.len()].copy_from_slice(fill);
        self.len += fill.len();
        if self.len < MIN_WINDOW_SAMPLES {
            return None;
        }
        let envelope = Envelope::measure(&self.pending);
        self.len = rest.len();
        self.pending[..self.len].copy_from_slice(rest);
        Some(envelope)
    }
}
