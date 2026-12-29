//! Airspy R2 / Mini source module — wraps `libairspy-rs` for the
//! pipeline.
//!
//! [`libairspy_rs::Device::start_rx`] owns the reader and consumer
//! threads. A tune or rate change starts a fresh RX run on the same
//! handle. Each run has a separate bounded channel, gated until setup
//! and settling finish. [`Source::read_samples`] drains it on the DSP
//! thread. When the DSP falls behind, blocks are
//! dropped at the bridge (counted and logged) rather than stalling
//! the driver's consumer thread — the driver additionally reports its
//! own ring drops per transfer via `dropped_samples`. After each join,
//! the final driver total accounts for any losses without a delivery.
//!
//! The device streams `Float32Iq`, so a delivered block is already
//! interleaved `[i0, q0, i1, q1, ..]` f32 — [`convert_samples`] pairs
//! the values into [`Complex`] and rescales the driver's ±0.5
//! fullscale to the pipeline's ±1.0 convention (see
//! [`FLOAT32_FULLSCALE_SCALE`]); no DC offset step is needed.

mod bias;
mod bridge;
mod diagnostics;
mod gain;
mod rx;

use bias::Session;
use bridge::{Counters, bridge_transfer};
use rx::{Setting, Stream};
use std::sync::Arc;

use libairspy_rs::commands::SampleType;
use libairspy_rs::device::{AIRSPY_RX_FREQ_RANGE_HZ, Device};
use sdr_pipeline::source_manager::{IqLoss, IqLossSnapshot, ReadOutcome, Source};
use sdr_types::{Complex, OutOfTunerRange, SourceError};

/// Composite linearity-gain step count (`airspy_set_linearity_gain`
/// accepts 0–21).
pub const LINEARITY_GAIN_STEPS: u8 = libairspy_rs::device::LINEARITY_GAIN_MAX + 1;

/// The linearity gain ladder presented through [`Source::gains`].
///
/// The `Source` trait models RTL-style "tenths of dB" gain tables,
/// but Airspy's canonical control is the unitless 0–21 composite
/// linearity index (each step programs a firmware-tuned LNA / mixer /
/// VGA triple; upstream publishes no calibrated dB value per step).
/// Encode step *N* as `N × 10` "tenths" so the existing gain plumbing
/// (dispatch, persistence, `GainList`) round-trips the step exactly
/// and the UI slider shows 0–21 in unit steps. Per issue #848.
pub const LINEARITY_GAIN_TENTHS: [i32; LINEARITY_GAIN_STEPS as usize] = [
    0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120, 130, 140, 150, 160, 170, 180, 190, 200,
    210,
];

/// Default only for an unset Airspy preference. Step zero is a valid choice.
pub const FIRST_TIME_LINEARITY_STEP: u8 = 14;

/// R2 defaults before a device has been opened. Replaced by the
/// device-reported list at `start()`.
pub const DEFAULT_SAMPLE_RATES: &[f64] = &[2_500_000.0, 10_000_000.0];

/// Bound on the block channel between the driver's consumer thread
/// and the DSP reader. At 65,536 pairs per unpacked transfer,
/// 16 blocks buffer about 105 ms at 10 MS/s or 419 ms at 2.5 MS/s.
const BLOCK_CHANNEL_BOUND: usize = 16;

/// Tolerance for "the requested rate already matches a firmware
/// rate" — hardware rates are whole hertz, so 0.5 Hz absorbs any
/// float jitter from config/UI round-trips without ever bridging
/// two distinct table entries. Per CR round 1 on PR #850.
const RATE_MATCH_TOLERANCE_HZ: f64 = 0.5;

/// Hz → MHz divisor for user-facing frequency text.
const HERTZ_PER_MHZ: f64 = 1_000_000.0;

/// What [`Source::name`] and a refused tune call this receiver.
const RECEIVER_NAME: &str = "Airspy";

/// Airspy `Float32Iq` fullscale reciprocal. The driver's float
/// output is `int12 / 4096` (C `SAMPLE_SCALE = 1/(1 << (15 -
/// SAMPLE_SHIFT))`), so a rail-to-rail ADC swing spans ±0.5 —
/// measured empirically against `airspy_rx -t 0` captures during the
/// #848 bring-up. The pipeline's fullscale convention is ±1.0 (RTL's
/// `(u8 − 127.4)/128`), so scale by 2 at conversion; without this the
/// input sits 6 dB low and every display/squelch expectation shifts.
pub const FLOAT32_FULLSCALE_SCALE: f32 = 2.0;

/// Convert one interleaved `Float32Iq` block into [`Complex`]
/// samples, rescaled to the pipeline's ±1.0 fullscale convention
/// (see [`FLOAT32_FULLSCALE_SCALE`]). Returns the number of complex
/// samples written (bounded by both the block and `output`).
pub fn convert_samples(raw: &[f32], output: &mut [Complex]) -> usize {
    let count = (raw.len() / 2).min(output.len());
    for (i, out) in output.iter_mut().take(count).enumerate() {
        *out = Complex::new(
            raw[i * 2] * FLOAT32_FULLSCALE_SCALE,
            raw[i * 2 + 1] * FLOAT32_FULLSCALE_SCALE,
        );
    }
    count
}

/// Map a trait-side gain dispatch (tenths, per
/// [`LINEARITY_GAIN_TENTHS`]) back to a linearity step, clamped to
/// the ladder.
pub fn linearity_step_from_tenths(gain_tenths: i32) -> u8 {
    let step = gain_tenths / 10;
    u8::try_from(step.clamp(0, i32::from(LINEARITY_GAIN_STEPS - 1))).unwrap_or(0)
}

/// Pick the supported rate closest to `requested`. The UI's persisted
/// rate may predate the device snapshot (or belong to the RTL rate
/// table until the Source-panel work in issue #848 phase 3 lands), so
/// a mismatch clamps with a warning instead of failing `start()`.
pub fn nearest_supported_rate(supported: &[f64], requested: f64) -> Option<f64> {
    nearest_rate_entry(supported, requested).map(|(_, rate)| rate)
}

/// Keep the firmware's table order. The driver interprets requests below
/// 1 MHz as indices, so selecting by index works for every listed rate.
fn nearest_rate_entry(supported: &[f64], requested: f64) -> Option<(u32, f64)> {
    (0_u32..)
        .zip(supported.iter().copied())
        .min_by(|(_, a), (_, b)| {
            (a - requested)
                .abs()
                .partial_cmp(&(b - requested).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .filter(|(_, rate)| rate.is_finite())
}

/// One delivered block plus the DSP-side read offset into it.
struct PendingBlock {
    lost: IqLoss,
    samples: Vec<f32>,
    /// f32 values (not complex samples) already consumed.
    consumed: usize,
}

/// Airspy IQ source for the pipeline.
pub struct AirspySource {
    device: Option<Session<Device>>,
    // Inject the driver peer at discovery, or use a lower-level callback
    // double for precise stream and control timing tests.
    #[cfg(test)]
    simulated: Option<libairspy_rs::test_util::SimulatedRadio>,
    #[cfg(test)]
    test_receiver: Option<rx::tests::Mock>,
    sample_rate: f64,
    frequency: f64,
    /// Device-reported IQ rates, snapshotted at open (f64 for the
    /// trait). [`DEFAULT_SAMPLE_RATES`] until the first open.
    sample_rates: Vec<f64>,
    /// Fresh queue and partial block for this RX run only.
    stream: Option<Stream>,
    // Retained through stop so even the last full queue is observable.
    losses: Arc<Counters>,
    gain: gain::GainState,
    /// Desired power for a named unit. First available always opens
    /// unpowered and accepts an explicit live toggle for this session.
    bias_tee: bool,
    /// Serial number of the device to open at `start()`; `None`
    /// opens the first enumerated device. Per #848 phase 5.
    device_serial: Option<u64>,
    /// Upconverter offset in Hz: the hardware tunes to
    /// `display frequency + offset` while `self.frequency` (and every
    /// caller) stays in display terms. 0.0 = no converter. Per issue
    /// #848 phase 4 (`SpyVerter` = +120 MHz).
    converter_offset_hz: f64,
}

impl Default for AirspySource {
    fn default() -> Self {
        Self::new()
    }
}

impl AirspySource {
    /// Create a new Airspy source. Opens the first enumerated device
    /// at `start()` unless [`Self::set_device_serial`] selected a
    /// specific unit.
    #[must_use]
    pub fn new() -> Self {
        Self {
            device: None,
            #[cfg(test)]
            test_receiver: None,
            #[cfg(test)]
            simulated: None,
            device_serial: None,
            sample_rate: DEFAULT_SAMPLE_RATES[0],
            frequency: 100_000_000.0,
            sample_rates: DEFAULT_SAMPLE_RATES.to_vec(),
            stream: None,
            losses: Arc::default(),
            gain: gain::GainState::default(),
            bias_tee: false,
            converter_offset_hz: 0.0,
        }
    }

    /// The serial selected for the next `start()`; `None` = first
    /// available device.
    #[must_use]
    pub fn device_serial(&self) -> Option<u64> {
        self.device_serial
    }

    /// Select which physical device the next `start()` opens. Takes
    /// effect on the next open — an already-running stream is not
    /// re-opened. Per #848 phase 5.
    pub fn set_device_serial(&mut self, serial: Option<u64>) {
        tracing::info!(?serial, "AirspySource::set_device_serial dispatch");
        if self.device_serial != serial {
            self.bias_tee = false;
            self.device_serial = serial;
        }
    }

    fn finish_session(
        &mut self,
        session: Option<Session<impl bias::BiasDevice>>,
    ) -> Result<(), SourceError> {
        // Keep the channel connected until stop_rx has requested stop and
        // joined. Otherwise a racing callback can turn Stop into a failure.
        let report = self.stream.as_ref().is_some_and(|stream| !stream.reported);
        let result = session.map_or(Ok(()), |session| session.finish(report, Some(&self.losses)));
        self.stream = None;
        self.gain.confirmed = None;
        result
    }

    fn open_selected(&self) -> Result<Session<Device>, SourceError> {
        #[cfg(test)]
        if let Some(radio) = &self.simulated {
            return Ok(Session::new(radio.open(), None));
        }
        Session::open(
            self.device_serial,
            || Device::open().map_err(|e| SourceError::OpenFailed(e.to_string())),
            |serial| {
                Device::open_verified(Some(serial))
                    .map(|(device, _)| device)
                    .map_err(|e| {
                        SourceError::OpenFailed(format!(
                            "Airspy {}: {e}. Check the Airspy Unit selection.",
                            format_device_serial(serial)
                        ))
                    })
            },
        )
    }

    fn configure(&mut self, device: &mut Device, hardware_hz: u32) -> Result<u32, SourceError> {
        // Latch Float32Iq BEFORE the rate snapshot: `try_samplerates()`
        // reports per-sample-type values (doubled for real types).
        device
            .set_sample_type(SampleType::Float32Iq)
            .map_err(|e| SourceError::OpenFailed(format!("set_sample_type: {e}")))?;
        self.sample_rates = device
            .try_samplerates()
            .map_err(|e| SourceError::OpenFailed(format!("Airspy rate discovery: {e}")))?
            .into_iter()
            .map(f64::from)
            .collect::<Vec<_>>();
        tracing::info!(
            rates = ?self.sample_rates,
            "AirspySource::start: device opened, firmware rate table snapshotted"
        );

        // Clamp the requested rate to the firmware table (a persisted
        // RTL-era rate must not fail Play — see `nearest_rate_entry`).
        let (index, rate) = nearest_rate_entry(&self.sample_rates, self.sample_rate)
            .ok_or_else(|| SourceError::OpenFailed("empty firmware rate table".into()))?;
        if (rate - self.sample_rate).abs() > RATE_MATCH_TOLERANCE_HZ {
            tracing::warn!(
                requested = self.sample_rate,
                clamped = rate,
                "AirspySource::start: unsupported rate clamped to nearest firmware rate"
            );
        }
        let applied = device
            .select_samplerate(index)
            .map_err(|e| SourceError::OpenFailed(format!("select_samplerate: {e}")))?;
        self.sample_rate = f64::from(applied);

        device.set_freq(hardware_hz).map_err(|e| {
            SourceError::TuneFailed(format!("{:.3} MHz: {e}", self.frequency / HERTZ_PER_MHZ))
        })?;

        Ok(applied)
    }

    /// The hardware frequency of a display frequency under the stored
    /// converter offset. See [`Self::translated_hz`].
    fn hardware_freq_hz(&self, display_hz: f64) -> Result<u32, SourceError> {
        Self::translated_hz(display_hz, self.converter_offset_hz)
    }

    fn out_of_range(display_hz: f64, offset_hz: f64) -> SourceError {
        SourceError::OutOfTunerRange(OutOfTunerRange {
            receiver: RECEIVER_NAME,
            display_hz,
            converter_offset_hz: offset_hz,
            range: AIRSPY_RX_FREQ_RANGE_HZ,
        })
    }

    /// The display frequency plus the converter offset, to the nearest
    /// hertz. Refuses only a sum that is not a `u32` hertz value.
    ///
    /// # Errors
    ///
    /// `InvalidParameter` for a sum that is not a number, and
    /// `OutOfTunerRange` for one below zero or above `u32::MAX`.
    ///
    /// This is all a closed source checks. Play stages the frequency before
    /// the offset, so a shortwave frequency arrives before the offset that
    /// makes it tunable. [`Self::tunable_hz`] checks the pair that reaches
    /// the tuner.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "hardware Hz is range checked before conversion"
    )]
    fn translated_hz(display_hz: f64, offset_hz: f64) -> Result<u32, SourceError> {
        let hw = (display_hz + offset_hz).round();
        if !hw.is_finite() {
            return Err(SourceError::InvalidParameter(format!(
                "{display_hz} Hz with converter offset {offset_hz} Hz is not a frequency"
            )));
        }
        if !(0.0..=f64::from(u32::MAX)).contains(&hw) {
            return Err(Self::out_of_range(display_hz, offset_hz));
        }
        Ok(hw as u32)
    }

    /// The hardware frequency, refused unless the tuner can reach it.
    ///
    /// Every frequency sent to the receiver passes through here. The driver
    /// does not check the range and the firmware accepts the request, so a
    /// frequency outside it would be reported as tuned (#1098).
    ///
    /// The range is the one `airspy_rx` accepts: 24 MHz up to, but not
    /// including, 1.9 GHz. Range Search plans inside the documented part of
    /// it, which ends at 1.75 GHz (`tuner_bands`).
    fn tunable_hz(display_hz: f64, offset_hz: f64) -> Result<u32, SourceError> {
        let hw = Self::translated_hz(display_hz, offset_hz)?;
        if AIRSPY_RX_FREQ_RANGE_HZ.contains(&hw) {
            Ok(hw)
        } else {
            Err(Self::out_of_range(display_hz, offset_hz))
        }
    }

    /// Whether a tune reaches a receiver now, not at the next start.
    fn is_open(&self) -> bool {
        #[cfg(test)]
        if self.test_receiver.is_some() {
            return true;
        }
        self.device.is_some()
    }

    /// Apply a hardware change only to a live session. An unopened source
    /// stores the request for standby configuration on the next start.
    fn change_if_open(
        &mut self,
        previous: Setting,
        requested: Setting,
    ) -> Result<Option<u32>, SourceError> {
        #[cfg(test)]
        if let Some(receiver) = &mut self.test_receiver {
            return Stream::change(&mut self.stream, receiver, previous, requested).map(Some);
        }
        self.device
            .as_mut()
            .map(|session| {
                Stream::change(&mut self.stream, &mut session.device, previous, requested)
            })
            .transpose()
    }

    /// Validate both halves of the request before touching the running receiver.
    /// A closed source stores the pair, and `start` checks what it commits.
    fn retune(&mut self, display_hz: f64, offset_hz: f64) -> Result<(), SourceError> {
        let target = if self.is_open() {
            Self::tunable_hz(display_hz, offset_hz)?
        } else {
            Self::translated_hz(display_hz, offset_hz)?
        };
        let previous = self.hardware_freq_hz(self.frequency)?;
        self.change_if_open(Setting::Frequency(previous), Setting::Frequency(target))?;
        self.frequency = display_hz;
        self.converter_offset_hz = offset_hz;
        Ok(())
    }
}

/// Enumerate the serial numbers of every connected Airspy device.
/// Thin wrapper over the driver so callers (the controller) don't
/// need a direct `libairspy_rs` dependency. Per #848 phase 5.
pub fn list_device_serials() -> Result<Vec<u64>, SourceError> {
    libairspy_rs::list_devices().map_err(|e| SourceError::OpenFailed(e.to_string()))
}

/// Format a device serial the way `airspy_info` prints it: 16
/// upper-hex digits, zero-padded.
#[must_use]
pub fn format_device_serial(serial: u64) -> String {
    format!("{serial:016X}")
}

/// Only a full, nonzero serial identifies a receiver. The driver treats
/// zero as a wildcard on some open paths.
#[must_use]
pub fn parse_device_serial(text: &str) -> Option<u64> {
    if text.len() != 16 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(text, 16)
        .ok()
        .filter(|&serial| serial != 0)
}

impl Source for AirspySource {
    fn name(&self) -> &'static str {
        RECEIVER_NAME
    }

    fn start(&mut self) -> Result<(), SourceError> {
        tracing::info!(
            sample_rate = self.sample_rate,
            frequency_hz = self.frequency,
            gain = ?self.gain.preference,
            bias_tee = self.bias_tee,
            "AirspySource::start: opening device"
        );
        if self.device.is_some() {
            return Err(SourceError::AlreadyRunning);
        }
        // Refuse a frequency the tuner cannot reach before the open.
        let hardware_hz = Self::tunable_hz(self.frequency, self.converter_offset_hz)?;
        let session = self.open_selected()?;

        let (session, stream) = self.gain.preference.start_session(
            session,
            self.bias_tee,
            |device| self.configure(device, hardware_hz),
            Stream::start,
        )?;
        stream.resume(self.bias_tee);
        self.losses = Arc::clone(&stream.losses);
        self.stream = Some(stream);
        self.gain.confirmed = Some(self.gain.preference);
        self.device = Some(session);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), SourceError> {
        #[cfg(test)]
        if let Some(receiver) = self.test_receiver.take() {
            return self.finish_session(Some(Session::new(receiver, self.device_serial)));
        }
        let session = self.device.take();
        self.finish_session(session)
    }

    fn tune(&mut self, frequency_hz: f64) -> Result<(), SourceError> {
        self.retune(frequency_hz, self.converter_offset_hz)
    }

    fn tune_fresh(&mut self, frequency_hz: f64) -> Result<(), SourceError> {
        let previous = Setting::Frequency(self.hardware_freq_hz(self.frequency)?);
        let next = Setting::Frequency(Self::tunable_hz(frequency_hz, self.converter_offset_hz)?);
        let session = self.device.as_mut().ok_or(SourceError::NotRunning)?;
        Stream::change_fresh(&mut self.stream, &mut session.device, previous, next)?;
        self.frequency = frequency_hz;
        Ok(())
    }

    fn tuner_bands(&self) -> &[std::ops::RangeInclusive<u32>] {
        if self.device.is_some() {
            &[libairspy_rs::device::DOCUMENTED_FREQ_RANGE_HZ]
        } else {
            &[]
        }
    }

    fn sample_rates(&self) -> &[f64] {
        &self.sample_rates
    }

    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn set_sample_rate(&mut self, rate: f64) -> Result<(), SourceError> {
        if !rate.is_finite() || rate <= 0.0 {
            return Err(SourceError::InvalidParameter(format!(
                "Invalid Airspy rate {rate}"
            )));
        }
        if self.device.is_none() && self.stream.is_none() {
            // A closed source may still have the last receiver's rate table.
            self.sample_rate = rate;
            return Ok(());
        }
        let index = |hz| {
            nearest_rate_entry(&self.sample_rates, hz)
                .map(|(index, _)| Setting::RateIndex(index))
                .ok_or_else(|| SourceError::InvalidParameter("empty rate table".into()))
        };
        let applied = self.change_if_open(index(self.sample_rate)?, index(rate)?)?;
        self.sample_rate = f64::from(applied.ok_or(SourceError::NotRunning)?);
        Ok(())
    }

    fn iq_loss(&self) -> Option<IqLossSnapshot> {
        let mut snapshot = self.losses.snapshot();
        if let Some(stream) = &self.stream {
            snapshot.read = stream.read_loss;
        }
        Some(snapshot)
    }

    fn read_samples(
        &mut self,
        output: &mut [Complex],
        max_wait: std::time::Duration,
    ) -> Result<ReadOutcome, SourceError> {
        let stream = self.stream.as_mut().ok_or(SourceError::NotRunning)?;
        #[cfg(test)]
        if let Some(receiver) = &self.test_receiver {
            return stream
                .read_run(receiver, output, max_wait)
                .map(ReadOutcome::from_count);
        }
        let session = self.device.as_ref().ok_or(SourceError::NotRunning)?;
        stream
            .read_run(&session.device, output, max_wait)
            .map(ReadOutcome::from_count)
    }

    fn set_gain(&mut self, gain_tenths: i32) -> Result<(), SourceError> {
        self.set_gain_profile(self.gain.preference.manual, gain_tenths)
    }

    fn set_gain_mode(&mut self, manual: bool) -> Result<(), SourceError> {
        self.set_gain_profile(manual, i32::from(self.gain.preference.step) * 10)
    }

    fn set_gain_profile(&mut self, manual: bool, gain_tenths: i32) -> Result<(), SourceError> {
        let request = gain::Profile {
            manual,
            step: linearity_step_from_tenths(gain_tenths),
        };
        self.gain
            .update(self.device.as_ref().map(|s| &s.device), request)
    }

    fn set_gain_by_index(&mut self, index: u32) -> Result<(), SourceError> {
        let Some(&gain_tenths) = usize::try_from(index)
            .ok()
            .and_then(|i| LINEARITY_GAIN_TENTHS.get(i))
        else {
            return Err(SourceError::InvalidParameter(format!(
                "gain index {index} out of range (linearity ladder has {} steps)",
                LINEARITY_GAIN_TENTHS.len()
            )));
        };
        self.set_gain(gain_tenths)
    }

    fn gains(&self) -> &[i32] {
        &LINEARITY_GAIN_TENTHS
    }

    fn set_bias_tee(&mut self, enabled: bool) -> Result<(), SourceError> {
        // First available can refer to a different receiver on every open.
        self.bias_tee = false;
        if let Some(session) = &mut self.device {
            if enabled && session.serial != self.device_serial {
                return Err(SourceError::InvalidParameter(
                    "Airspy selection changed. Restart playback first.".into(),
                ));
            }
            let stream = self.stream.as_mut().ok_or(SourceError::NotRunning)?;
            stream.pause();
            let result = session.set_bias(enabled);
            // A failed transfer can still change the GPIO.
            stream.resume(true);
            result?;
        } else if enabled && self.device_serial.is_none_or(|sn| sn == 0) {
            return Err(SourceError::NotRunning);
        }
        self.bias_tee = enabled && self.device_serial.is_some();
        Ok(())
    }

    fn set_converter_offset(&mut self, offset_hz: f64) -> Result<(), SourceError> {
        self.retune(self.frequency, offset_hz)
    }
}

#[cfg(test)]
mod tests;
