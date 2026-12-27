//! Spectral nominations for one tuned window. A nomination only requests
//! verification through the selected receiver's squelch and tone gates.
//! It never grants audio, transcript ownership or priority interruption.

use super::ScanCluster;
use crate::ScannerChannel;
use sdr_dsp::fft::{FftEngine, RustFftEngine};
use sdr_dsp::window;
use sdr_types::{Complex, DemodMode, DspError, NFM_MAX_BANDWIDTH, NFM_MIN_BANDWIDTH};

mod band;
use band::Band;

// At most 100 looks per second. Even the narrowest channel needs at
// least twelve bins across the passband. Cap memory for bad rate reports.
const LOOKS_PER_SECOND: f64 = 100.0;
const MAX_BIN_HZ: f64 = 250.0;
const MIN_CHANNEL_BINS: f64 = 12.0;
const MAX_FFT: u32 = 131_072;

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
pub struct ClusterDetector {
    fft: RustFftEngine,
    frame: Vec<Complex>,
    window: Vec<f32>,
    window_sum: f64,
    prefix: Vec<f64>,
    bands: Vec<Band>,
    activity: Vec<ChannelActivity>,
    stride: usize,
    position: usize,
    elapsed: u64,
}

impl ClusterDetector {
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
        if !cluster.center_range_hz.contains(&center_hz) {
            return Err(DetectorError::InvalidCenter);
        }
        let indices = &cluster.channel_indices;
        let len = fft_length(channels, indices, sample_rate_hz)?;
        let mut bands = Vec::with_capacity(indices.len());
        let mut activity = Vec::with_capacity(indices.len());
        for &index in indices {
            bands.push(Band::new(
                &channels[index],
                index,
                center_hz,
                sample_rate_hz,
                len,
            )?);
            activity.push(ChannelActivity {
                channel_index: index,
                candidate: false,
            });
        }

        #[allow(clippy::cast_possible_truncation)]
        let window: Vec<_> = (0..len)
            .map(|i| window::blackman_harris(f64::from(i), f64::from(len)) as f32)
            .collect();
        let len = len as usize;
        // fft_length bounds the rate by MAX_FFT * MAX_BIN_HZ.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let stride = (sample_rate_hz / LOOKS_PER_SECOND).ceil() as usize;
        Ok(Self {
            fft: RustFftEngine::new(len)?,
            frame: vec![Complex::default(); len],
            window_sum: window.iter().copied().map(f64::from).sum(),
            window,
            prefix: vec![0.0; len + 2],
            bands,
            activity,
            stride: stride.max(len),
            position: 0,
            elapsed: 0,
        })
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
        remove_dc_and_window(&mut self.frame, &self.window, self.window_sum);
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

// Remove the weighted mean so a constant tuner spur cannot leak into
// neighboring channels through the window. Preserve modulated sidebands.
#[allow(clippy::cast_possible_truncation)]
fn remove_dc_and_window(frame: &mut [Complex], window: &[f32], weight: f64) {
    let mut re = 0.0;
    let mut im = 0.0;
    for (sample, &w) in frame.iter().zip(window) {
        re += f64::from(sample.re) * f64::from(w);
        im += f64::from(sample.im) * f64::from(w);
    }
    let dc = Complex::new((re / weight) as f32, (im / weight) as f32);
    for (sample, &w) in frame.iter_mut().zip(window) {
        *sample = (*sample - dc) * w;
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn fft_length(
    channels: &[ScannerChannel],
    indices: &[usize],
    rate: f64,
) -> Result<u32, DetectorError> {
    if indices.is_empty() || !indices.windows(2).all(|pair| pair[0] < pair[1]) {
        return Err(DetectorError::InvalidMembership);
    }
    let mut bin_hz = MAX_BIN_HZ;
    for &index in indices {
        let ch = channels
            .get(index)
            .ok_or(DetectorError::InvalidMembership)?;
        if ch.demod_mode != DemodMode::Nfm
            || !(NFM_MIN_BANDWIDTH..=NFM_MAX_BANDWIDTH).contains(&ch.bandwidth)
        {
            return Err(DetectorError::UnsupportedChannel { index });
        }
        bin_hz = bin_hz.min(ch.bandwidth / MIN_CHANNEL_BINS);
    }
    let bins = (rate / bin_hz).ceil();
    if !rate.is_finite() || rate <= 0.0 || bins > f64::from(MAX_FFT) {
        return Err(DetectorError::UnsupportedRate);
    }
    Ok((bins as u32).max(64).next_power_of_two())
}

#[cfg(test)]
mod tests;
