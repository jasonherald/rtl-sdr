//! Spectral nominations for one tuned window. A nomination only requests
//! verification through the selected receiver's squelch and tone gates.
//! It never grants audio, transcript ownership or priority interruption.

use super::ScanCluster;
use crate::ScannerChannel;
use sdr_dsp::fft::{FftEngine, RustFftEngine};
use sdr_dsp::window;
use sdr_types::{Complex, DspError};
use std::time::Duration;

mod band;
use band::Band;

const LOOKS_PER_SECOND: f64 = 100.0;

/// The square of the mean amplitude of noise, as a part of its mean power. Its
/// amplitude has a Rayleigh distribution.
const MEAN_AMPLITUDE_OF_NOISE: f64 = std::f64::consts::FRAC_PI_4;

/// Why this window needs replanning or a sequential fallback.
#[derive(Debug, thiserror::Error)]
pub enum DetectorError {
    #[error("Detector center is outside the planned window")]
    InvalidCenter,
    #[error("Cluster must contain ordered indices into the channel snapshot")]
    InvalidMembership,
    #[error("Detector cannot resolve channels at this sample rate")]
    UnsupportedRate,
    #[error("Entry {index} is not a supported NFM passband at this center and rate")]
    UnsupportedChannel { index: usize },
    #[error("Too few noise reference bins for entry {index}")]
    InsufficientReference { index: usize },
    #[error(transparent)]
    Fft(#[from] DspError),
}

/// One bookmark's current nomination, in the planner's original order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelActivity {
    /// Index in the original bookmark snapshot, including duplicate frequencies.
    pub channel_index: usize,
    /// Request verification only. This can be true even for the wrong CTCSS.
    pub candidate: bool,
}

/// A sample-clocked detector independent of the display FFT and its gates.
/// All transforms, filter geometry and scratch buffers are prepared at setup.
/// The caller owns settling and must verify each nomination before routing
/// audio. This library stage of #888 leaves sequential scanning unchanged.
pub struct ClusterDetector {
    fft: RustFftEngine,
    frame: Vec<Complex>,
    window: Vec<f32>,
    window_sum: f64,
    /// Turns a sum of bins into the power of the samples in that band.
    power_scale: f64,
    /// The power of the constant part that the last look took away.
    dc_power: f64,
    prefix: Vec<f64>,
    bands: Vec<Band>,
    // Selection consumes the same ordered membership and timing used
    // for nominations, including FFTs longer than the nominal interval.
    pub(super) activity: Vec<ChannelActivity>,
    pub(super) sample_rate_hz: f64,
    pub(super) stride: usize,
    position: usize,
    elapsed: u64,
}

impl ClusterDetector {
    /// Check trial window membership without allocating FFT engines and IQ
    /// buffers for the different candidate centers of a Range Search, or the
    /// different sizes of a bookmark window.
    pub(crate) fn check_bands(
        channels: &[ScannerChannel],
        indices: &[usize],
        center_hz: u64,
        rate: f64,
        span_hz: Option<u32>,
    ) -> Result<(), DetectorError> {
        band::plan(channels, indices, center_hz, rate, span_hz).map(|_| ())
    }

    /// Use the same snapshot as the planner, the actual tuned center and
    /// the effective complex rate **after** frontend decimation. Rebuild on
    /// changes to membership, geometry, sample rate or tuning.
    ///
    /// # Errors
    ///
    /// Rejects the entire window if any member is missing, out of range,
    /// undersampled or lacks sufficient surrounding spectrum to estimate noise.
    pub fn new(
        channels: &[ScannerChannel],
        cluster: &ScanCluster,
        center_hz: u64,
        sample_rate_hz: f64,
    ) -> Result<Self, DetectorError> {
        Self::with_reference_span(channels, cluster, center_hz, sample_rate_hz, None)
    }

    pub(super) fn with_reference_span(
        channels: &[ScannerChannel],
        cluster: &ScanCluster,
        center_hz: u64,
        sample_rate_hz: f64,
        span_hz: Option<u32>,
    ) -> Result<Self, DetectorError> {
        if !cluster.center_range_hz.contains(&center_hz) {
            return Err(DetectorError::InvalidCenter);
        }
        let (len, bands) = band::plan(
            channels,
            &cluster.channel_indices,
            center_hz,
            sample_rate_hz,
            span_hz,
        )?;
        let activity = cluster
            .channel_indices
            .iter()
            .map(|&channel_index| ChannelActivity {
                channel_index,
                candidate: false,
            })
            .collect();

        let window: Vec<_> = (0..len)
            .map(|i| single(window::blackman_harris(f64::from(i), f64::from(len))))
            .collect();
        let window_power: f64 = window.iter().map(|&w| f64::from(w).powi(2)).sum();
        let power_scale = 1.0 / (f64::from(len) * window_power);
        let len = len as usize;
        Ok(Self {
            fft: RustFftEngine::new(len)?,
            frame: vec![Complex::default(); len],
            window_sum: window.iter().copied().map(f64::from).sum(),
            power_scale,
            dc_power: 0.0,
            window,
            prefix: vec![0.0; len + 2],
            bands,
            activity,
            sample_rate_hz,
            stride: Self::nominal_stride(sample_rate_hz).max(len),
            position: 0,
            elapsed: 0,
        })
    }

    // The band planner bounds the rate by MAX_FFT * MAX_BIN_HZ.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(super) fn nominal_stride(rate: f64) -> usize {
        (rate / LOOKS_PER_SECOND).ceil() as usize
    }

    /// Return a slot only on the actual rising edge, never on a later
    /// retry or a carrier that was active when the window opened.
    pub(super) fn onset_slot(&self, index: usize) -> Option<usize> {
        // Narrow filters can require a longer FFT. Keep those on
        // standard verification so the pre-roll stays near 30 ms.
        if self.stride > Self::nominal_stride(self.sample_rate_hz) {
            return None;
        }
        let slot = self
            .activity
            .iter()
            .position(|a| a.channel_index == index)?;
        self.bands[slot].onset().then_some(slot)
    }

    pub(super) fn sustained(&self, slot: usize) -> bool {
        self.bands[slot].sustained()
    }

    /// How loud the channel was in the last look, as [`PowerSquelch`] would
    /// measure it behind a filter of the channel's width. None while there is
    /// a call, or something else well above the spectrum beside it.
    ///
    /// The filter passes as much noise as an ideal one of that width, and the
    /// bins are one. What differs is the measure: the squelch takes the mean
    /// amplitude, which for noise is less than the root of the mean power.
    ///
    /// [`PowerSquelch`]: sdr_dsp::noise::PowerSquelch
    pub(super) fn quiet_level_db(&self, slot: usize) -> Option<f32> {
        let band = &self.bands[slot];
        let mut power = band.quiet_power()? * self.power_scale;
        if band.covers(self.frame.len() / 2) {
            // The receive path still has it.
            power += self.dc_power;
        }
        Some(single(10.0 * (power * MEAN_AMPLITUDE_OF_NOISE).log10()))
    }

    /// How much time one look stands for.
    pub(super) fn look(&self) -> Duration {
        let samples = f64::from(u32::try_from(self.stride).unwrap_or(u32::MAX));
        Duration::try_from_secs_f64(samples / self.sample_rate_hz).unwrap_or_default()
    }

    /// The first FFT completes before the first full stride. This is
    /// called only at reset or immediately after a frame boundary.
    pub(super) fn next_interval(&self) -> usize {
        if self.elapsed == 0 {
            self.frame.len()
        } else {
            self.stride
        }
    }

    /// Discard partial samples, noise history and nominations at a stream
    /// discontinuity. The next frame starts a fresh sample clock.
    pub fn reset(&mut self) {
        self.position = 0;
        self.elapsed = 0;
        self.clear_activity();
    }

    fn clear_activity(&mut self) {
        for (band, status) in self.bands.iter_mut().zip(&mut self.activity) {
            band.reset();
            status.candidate = false;
        }
    }

    /// Feed contiguous, inversion-corrected IQ from the frontend, before
    /// the VFO. Supply only settled samples. The callback sees every update
    /// even if a single input block spans several looks. Its timestamp is
    /// the exclusive sample count from construction or reset.
    ///
    /// # Errors
    ///
    /// An FFT backend error resets the detector and is returned to the caller.
    pub fn push(
        &mut self,
        mut samples: &[Complex],
        mut on_frame: impl FnMut(u64, &[ChannelActivity]),
    ) -> Result<(), DspError> {
        while !samples.is_empty() {
            let collecting = self.position < self.frame.len();
            let limit = if collecting {
                self.frame.len()
            } else {
                self.stride
            };
            let count = (limit - self.position).min(samples.len());
            if collecting {
                self.frame[self.position..self.position + count].copy_from_slice(&samples[..count]);
            }
            self.position += count;
            self.elapsed += count as u64;
            samples = &samples[count..];
            if self.position == self.frame.len() {
                if let Err(error) = self.analyze() {
                    self.reset();
                    return Err(error);
                }
                on_frame(self.elapsed, &self.activity);
            }
            if self.position == self.stride {
                self.position = 0;
            }
        }
        Ok(())
    }

    fn analyze(&mut self) -> Result<(), DspError> {
        self.dc_power = remove_dc_and_window(&mut self.frame, &self.window, self.window_sum);
        self.fft.forward(&mut self.frame)?;
        // Signed RF order, with the Nyquist bin repeated at the right
        // edge so both edge passbands can include half of it.
        let half = self.frame.len() / 2;
        let (positive, negative) = self.frame.split_at(half);
        let mut sum = 0.0;
        for (bin, cumulative) in negative
            .iter()
            .chain(positive)
            .chain(&negative[..1])
            .zip(&mut self.prefix[1..])
        {
            sum += f64::from(bin.re).powi(2) + f64::from(bin.im).powi(2);
            *cumulative = sum;
        }
        if !sum.is_finite() {
            // An invalid transform must not poison future noise estimates.
            self.clear_activity();
            return Ok(());
        }
        for (band, status) in self.bands.iter_mut().zip(&mut self.activity) {
            status.candidate = band.update(&self.prefix);
        }
        Ok(())
    }
}

/// Samples and levels need no more than single precision.
#[allow(clippy::cast_possible_truncation)]
fn single(value: f64) -> f32 {
    value as f32
}

// Remove the weighted mean so a constant tuner spur cannot leak into
// neighboring channels through the window. Preserve modulated sidebands.
// Returns the power of what it removed.
fn remove_dc_and_window(frame: &mut [Complex], window: &[f32], weight: f64) -> f64 {
    let mut re = 0.0;
    let mut im = 0.0;
    for (sample, &w) in frame.iter().zip(window) {
        re += f64::from(sample.re) * f64::from(w);
        im += f64::from(sample.im) * f64::from(w);
    }
    let (re, im) = (re / weight, im / weight);
    let dc = Complex::new(single(re), single(im));
    for (sample, &w) in frame.iter_mut().zip(window) {
        *sample = (*sample - dc) * w;
    }
    re * re + im * im
}

#[cfg(test)]
mod tests;
