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
//! interleaved `[i0, q0, i1, q1, ..]` f32 — `convert_samples` pairs
//! the values into [`Complex`] and rescales them to the pipeline's
//! ±1.0 fullscale convention, because a full-scale tone arrives with
//! magnitude 0.5 (see `FLOAT32_FULLSCALE_SCALE`); no DC offset step
//! is needed.

mod bias;
mod bridge;
mod diagnostics;
mod failure;
mod gain;
mod rx;

use bias::Session;
use bridge::{Counters, Halt, bridge_transfer};
pub use failure::ScanError;
use failure::{Failure, Step};
use rx::{Request, Stream};
use std::num::NonZeroU64;
use std::sync::Arc;

use libairspy_rs::commands::SampleType;
use libairspy_rs::device::{AIRSPY_RX_FREQ_RANGE_HZ, Device};
use libairspy_rs::{Error, SelectionError};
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
const LINEARITY_GAIN_TENTHS: [i32; LINEARITY_GAIN_STEPS as usize] = [
    0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120, 130, 140, 150, 160, 170, 180, 190, 200,
    210,
];

/// One linearity step in the "tenths" of the [`Source`] gain calls: step
/// *N* travels as `N × 10` (see `LINEARITY_GAIN_TENTHS`). It goes when
/// that encoding does (#1071).
pub const TENTHS_PER_LINEARITY_STEP: i32 = 10;

/// Default only for an unset Airspy preference. Step zero is a valid choice.
pub const FIRST_TIME_LINEARITY_STEP: u8 = 14;

/// What a source is tuned to before its first tune: 100 MHz, which is
/// the controller's own default centre and inside the tuner's range.
const DEFAULT_FREQUENCY_HZ: f64 = 100_000_000.0;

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

/// What [`Source::name`] and a tune outside the tuner's range call this
/// receiver.
const RECEIVER_NAME: &str = "Airspy";

/// Scales the driver's IQ output to the pipeline's fullscale.
///
/// The driver scales a 12-bit ADC sample to ±1.0. Its conversion from
/// real samples to IQ (a shift by a quarter of the real rate, then a
/// half-band filter) keeps one of the two sidebands of a real tone,
/// which halves the tone's amplitude. A full-scale tone therefore
/// arrives here with magnitude 0.5: measured on the driver's converter
/// (0.50 across its passband) and seen in `airspy_rx -t 0` captures
/// during the #848 bring-up. The pipeline's fullscale convention is
/// ±1.0 (RTL's `(u8 − 127.4)/128`), so scale by 2 at conversion.
/// Without this the input sits 6 dB low and every display and squelch
/// level shifts.
///
/// The factor is for the IQ sample types only. A real sample type has
/// both sidebands, is not halved, and must not be scaled by it.
const FLOAT32_FULLSCALE_SCALE: f32 = 2.0;

/// Convert one interleaved `Float32Iq` block into [`Complex`]
/// samples, rescaled to the pipeline's ±1.0 fullscale convention
/// (see [`FLOAT32_FULLSCALE_SCALE`]). Returns the number of complex
/// samples written (bounded by both the block and `output`).
fn convert_samples(raw: &[f32], output: &mut [Complex]) -> usize {
    // A trailing odd value is not a pair, and is left out.
    let (pairs, _) = raw.as_chunks::<2>();
    let converted = pairs.iter().zip(output.iter_mut());
    let count = converted.len();
    for (&[i, q], out) in converted {
        *out = Complex::new(i * FLOAT32_FULLSCALE_SCALE, q * FLOAT32_FULLSCALE_SCALE);
    }
    count
}

/// The linearity step for the tenths of a gain call (see
/// [`LINEARITY_GAIN_TENTHS`]): the highest step that is not above them,
/// and step zero for tenths below the ladder. The gain calls of
/// [`Source`] take any number of tenths, so a value that names no step
/// is brought onto the ladder and not refused.
fn linearity_step_from_tenths(gain_tenths: i32) -> u8 {
    (0..LINEARITY_GAIN_STEPS)
        .rev()
        .find(|&step| i32::from(step) * TENTHS_PER_LINEARITY_STEP <= gain_tenths)
        .unwrap_or(0)
}

/// Pick the supported rate closest to `requested`, with its index in the
/// table. The requested rate need not be in this unit's table (a rate
/// saved on an R2 and now played on a Mini, for example), so a mismatch
/// clamps with a warning instead of failing `start()`.
///
/// Keep the firmware's table order. The driver interprets requests below
/// 1 MHz as indices, so selecting by index works for every listed rate.
fn nearest_rate_entry(supported: &[f64], requested: f64) -> Option<(u32, f64)> {
    (0_u32..)
        .zip(supported.iter().copied())
        .min_by(|(_, a), (_, b)| (a - requested).abs().total_cmp(&(b - requested).abs()))
}

/// Opens the receiver for one Play session: the first available one for
/// `None`, otherwise the one with this serial.
type Opener = Box<dyn Fn(Option<NonZeroU64>) -> Result<Device, SourceError> + Send>;

/// The driver's open calls. They scan the USB bus and cannot find a
/// simulated radio, so tests replace the opener and never run this.
fn open_usb(selected: Option<NonZeroU64>) -> Result<Device, SourceError> {
    open_with(selected, Device::open, |serial| {
        Device::open_verified(Some(serial)).map(|(device, _)| device)
    })
}

/// Make the open call that a selection asks for: `first_available` for
/// `None`, otherwise `by_serial` with the selected serial. A selected
/// unit that cannot be opened is a failure with its serial, and never a
/// reason to open another unit: antenna power is granted to a serial.
fn open_with(
    selected: Option<NonZeroU64>,
    first_available: impl FnOnce() -> Result<Device, Error>,
    by_serial: impl FnOnce(u64) -> Result<Device, SelectionError>,
) -> Result<Device, SourceError> {
    let Some(serial) = selected.map(NonZeroU64::get) else {
        return first_available().map_err(|error| Failure::Open(error).into());
    };
    by_serial(serial).map_err(|error| Failure::Select { serial, error }.into())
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
    /// [`open_usb`], except in tests.
    opener: Opener,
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
    device_serial: Option<NonZeroU64>,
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
            opener: Box::new(open_usb),
            device_serial: None,
            sample_rate: DEFAULT_SAMPLE_RATES[0],
            frequency: DEFAULT_FREQUENCY_HZ,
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
    pub fn device_serial(&self) -> Option<NonZeroU64> {
        self.device_serial
    }

    /// Select which physical device the next `start()` opens. Takes
    /// effect on the next open — an already-running stream is not
    /// re-opened. Per #848 phase 5.
    pub fn set_device_serial(&mut self, serial: Option<NonZeroU64>) {
        tracing::info!(?serial, "AirspySource::set_device_serial dispatch");
        if self.device_serial != serial {
            self.bias_tee = false;
            self.device_serial = serial;
        }
    }

    /// Send a bias-T request to the open receiver. With none open, only
    /// say whether the request can wait for the next start. The caller
    /// keeps the preference.
    fn request_bias_tee(&mut self, enabled: bool) -> Result<(), SourceError> {
        let Some(session) = &mut self.device else {
            // Power for "first available" cannot wait: nobody knows yet
            // which receiver that will be.
            return if enabled && self.device_serial.is_none() {
                Err(SourceError::NotRunning)
            } else {
                Ok(())
            };
        };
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
        result
    }

    fn finish_session(
        &mut self,
        session: Option<Session<impl bias::BiasDevice>>,
    ) -> Result<(), SourceError> {
        // Keep the channel connected until stop_rx has requested stop and
        // joined. Otherwise a racing callback can turn Stop into a failure.
        let stream = self.stream.as_ref();
        let report = stream.is_some_and(|stream| !stream.reported());
        let halt = stream.map(Stream::halt_record);
        let result = session.map_or(Ok(()), |session| {
            session.finish(report, halt, Some(&self.losses))
        });
        self.stream = None;
        self.gain.confirmed = None;
        result
    }

    fn open_selected(&self) -> Result<Session<Device>, SourceError> {
        Session::open(self.device_serial, &self.opener)
    }

    fn configure(&mut self, device: &mut Device, hardware_hz: u32) -> Result<u32, SourceError> {
        let failed = |step| move |error| Failure::Configure { step, error };
        // Latch Float32Iq BEFORE the rate snapshot: `try_samplerates()`
        // reports per-sample-type values (doubled for real types).
        device
            .set_sample_type(SampleType::Float32Iq)
            .map_err(failed(Step::SampleType))?;
        self.sample_rates = device
            .try_samplerates()
            .map_err(failed(Step::RateTable))?
            .into_iter()
            .map(f64::from)
            .collect::<Vec<_>>();
        tracing::info!(
            rates = ?self.sample_rates,
            "AirspySource::start: device opened, firmware rate table snapshotted"
        );

        // Clamp the requested rate to the firmware table (a rate that
        // is not in this unit's table must not fail Play — see
        // `nearest_rate_entry`).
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
            .map_err(failed(Step::Rate))?;
        self.sample_rate = f64::from(applied);

        let display_hz = self.frequency;
        device
            .set_freq(hardware_hz)
            .map_err(|error| Failure::StartTune { display_hz, error })?;

        Ok(applied)
    }

    /// The hardware frequency of a display frequency under the stored
    /// converter offset. See [`Self::translated_hz`].
    fn hardware_freq_hz(&self, display_hz: f64) -> Result<u32, SourceError> {
        Self::translated_hz(display_hz, self.converter_offset_hz)
    }

    /// The frequency in force, as the request that put it in force. A
    /// change of it names this one as the previous setting.
    fn tuned(&self) -> Result<Request, SourceError> {
        Ok(Request::Frequency {
            tuner_hz: self.hardware_freq_hz(self.frequency)?,
            display_hz: self.frequency,
        })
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
        self.device.is_some()
    }

    /// Apply a hardware change only to a live session. An unopened source
    /// stores the request for standby configuration on the next start.
    fn change_if_open(
        &mut self,
        previous: Request,
        requested: Request,
    ) -> Result<Option<u32>, SourceError> {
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
        let requested = Request::Frequency {
            tuner_hz: target,
            display_hz,
        };
        self.change_if_open(self.tuned()?, requested)?;
        self.frequency = display_hz;
        self.converter_offset_hz = offset_hz;
        Ok(())
    }
}

/// Enumerate the serial numbers of every connected Airspy device.
/// Thin wrapper over the driver so callers (the controller) don't
/// need a direct `libairspy_rs` dependency. Per #848 phase 5.
///
/// # Errors
///
/// The search of the USB bus failed. Nothing was opened.
pub fn list_device_serials() -> Result<Vec<u64>, ScanError> {
    scanned(libairspy_rs::list_devices())
}

/// What a unit scan found. A failure reads in plain words, so the
/// driver's own text goes to the log.
fn scanned(scan: Result<Vec<u64>, libairspy_rs::Error>) -> Result<Vec<u64>, ScanError> {
    scan.map_err(|error| {
        tracing::warn!(%error, "Airspy unit scan failed");
        ScanError(error)
    })
}

/// Format a device serial the way `airspy_info` prints it: 16
/// upper-hex digits, zero-padded.
#[must_use]
pub fn format_device_serial(serial: u64) -> String {
    format!("{serial:016X}")
}

/// Only a full, nonzero serial identifies a receiver. The driver treats
/// zero as a wildcard on some open paths, so the serial of a selected
/// unit is a [`NonZeroU64`] from here on, and no later code checks it.
#[must_use]
pub fn parse_device_serial(text: &str) -> Option<NonZeroU64> {
    if text.len() != 16 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(text, 16).ok().and_then(NonZeroU64::new)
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
        self.losses = Arc::clone(stream.losses());
        self.stream = Some(stream);
        self.gain.confirmed = Some(self.gain.preference);
        self.device = Some(session);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), SourceError> {
        let session = self.device.take();
        self.finish_session(session)
    }

    fn tune(&mut self, frequency_hz: f64) -> Result<(), SourceError> {
        self.retune(frequency_hz, self.converter_offset_hz)
    }

    fn tune_fresh(&mut self, frequency_hz: f64) -> Result<(), SourceError> {
        let previous = self.tuned()?;
        let next = Request::Frequency {
            tuner_hz: Self::tunable_hz(frequency_hz, self.converter_offset_hz)?,
            display_hz: frequency_hz,
        };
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
        if !self.is_open() {
            // A closed source may still have the last receiver's rate table.
            self.sample_rate = rate;
            return Ok(());
        }
        let entry = |hz| {
            nearest_rate_entry(&self.sample_rates, hz)
                .map(|(index, hz)| Request::Rate { index, hz })
                .ok_or_else(|| SourceError::InvalidParameter("empty rate table".into()))
        };
        let applied = self.change_if_open(entry(self.sample_rate)?, entry(rate)?)?;
        self.sample_rate = f64::from(applied.ok_or(SourceError::NotRunning)?);
        Ok(())
    }

    fn iq_loss(&self) -> Option<IqLossSnapshot> {
        let mut snapshot = self.losses.snapshot();
        if let Some(stream) = &self.stream {
            snapshot.read = stream.read_loss();
        }
        Some(snapshot)
    }

    fn read_samples(
        &mut self,
        output: &mut [Complex],
        max_wait: std::time::Duration,
    ) -> Result<ReadOutcome, SourceError> {
        let stream = self.stream.as_mut().ok_or(SourceError::NotRunning)?;
        let session = self.device.as_ref().ok_or(SourceError::NotRunning)?;
        stream
            .read_run(&session.device, output, max_wait)
            .map(ReadOutcome::from_count)
    }

    fn set_gain(&mut self, gain_tenths: i32) -> Result<(), SourceError> {
        self.set_gain_profile(self.gain.preference.manual, gain_tenths)
    }

    fn set_gain_mode(&mut self, manual: bool) -> Result<(), SourceError> {
        let tenths = i32::from(self.gain.preference.step) * TENTHS_PER_LINEARITY_STEP;
        self.set_gain_profile(manual, tenths)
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
        let result = self.request_bias_tee(enabled);
        // A request that was refused or that failed leaves the preference
        // off, also when it was on: the antenna power must not follow the
        // user to another unit. "First available" keeps no preference at
        // all, because it can be a different receiver on every open.
        self.bias_tee = result.is_ok() && enabled && self.device_serial.is_some();
        result
    }

    fn set_converter_offset(&mut self, offset_hz: f64) -> Result<(), SourceError> {
        self.retune(self.frequency, offset_hz)
    }
}

#[cfg(test)]
mod tests;
