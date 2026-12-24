//! Airspy R2 / Mini source module — wraps `libairspy-rs` for the
//! pipeline.
//!
//! Unlike the RTL-SDR source, no bespoke USB reader thread is needed:
//! [`libairspy_rs::Device::start_rx`] owns the bulk-transfer reader and
//! consumer threads and delivers converted sample blocks through a
//! callback, and every control request (`set_freq`, gains, bias-T)
//! takes `&self` and is safe mid-stream. The callback here bridges
//! each block into a bounded channel; [`Source::read_samples`] drains
//! it on the DSP thread. When the DSP falls behind, blocks are
//! dropped at the bridge (counted and logged) rather than stalling
//! the driver's consumer thread — the driver additionally reports its
//! own ring drops per transfer via `dropped_samples`.
//!
//! The device streams `Float32Iq`, so a delivered block is already
//! interleaved `[i0, q0, i1, q1, ..]` f32 — [`convert_samples`] pairs
//! the values into [`Complex`] and rescales the driver's ±0.5
//! fullscale to the pipeline's ±1.0 convention (see
//! [`FLOAT32_FULLSCALE_SCALE`]); no DC offset step is needed.

mod bias;

use bias::Session;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};

use libairspy_rs::commands::SampleType;
use libairspy_rs::conversion::Samples;
use libairspy_rs::device::Device;
use sdr_pipeline::source_manager::Source;
use sdr_types::{Complex, SourceError};

/// Composite linearity-gain step count (`airspy_set_linearity_gain`
/// accepts 0–21).
pub const LINEARITY_GAIN_STEPS: u8 = 22;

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

/// First-time-user fallback linearity step. Mid-ladder — enough gain
/// to hear broadcast FM on a bare whip without saturating an
/// LNA-equipped chain; the UI's persisted `SetGain` dispatch replaces
/// it within one controller tick (same contract as the RTL source's
/// first-time 29.7 dB default).
pub const FIRST_TIME_LINEARITY_STEP: u8 = 14;

/// R2 defaults before a device has been opened. Replaced by the
/// device-reported list at `start()`.
pub const DEFAULT_SAMPLE_RATES: &[f64] = &[2_500_000.0, 10_000_000.0];

/// Bound on the block channel between the driver's consumer thread
/// and the DSP reader. The driver delivers ~16 blocks/s at 10 Msps
/// (65536-sample transfers), so 16 blocks ≈ 1 s of buffered audio —
/// the same headroom the RTL ring provides.
const BLOCK_CHANNEL_BOUND: usize = 16;

/// Tolerance for "the requested rate already matches a firmware
/// rate" — hardware rates are whole hertz, so 0.5 Hz absorbs any
/// float jitter from config/UI round-trips without ever bridging
/// two distinct table entries. Per CR round 1 on PR #850.
const RATE_MATCH_TOLERANCE_HZ: f64 = 0.5;

/// Hz → MHz divisor for user-facing frequency text.
const HERTZ_PER_MHZ: f64 = 1_000_000.0;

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
    samples: Vec<f32>,
    /// f32 values (not complex samples) already consumed.
    consumed: usize,
}

/// Airspy IQ source for the pipeline.
pub struct AirspySource {
    device: Option<Session<Device>>,
    sample_rate: f64,
    frequency: f64,
    /// Device-reported IQ rates, snapshotted at open (f64 for the
    /// trait). [`DEFAULT_SAMPLE_RATES`] until the first open.
    sample_rates: Vec<f64>,
    /// DSP-side receiver of delivered blocks; `Some` while streaming.
    blocks: Option<Receiver<Vec<f32>>>,
    /// Block currently being drained by `read_samples`.
    current: Option<PendingBlock>,
    /// Set by the bridge callback when the driver reports the stream
    /// ended (device error / unplug) so `read_samples` can surface it.
    stream_dead: Arc<AtomicBool>,
    /// Blocks dropped at the bridge because the DSP fell behind.
    bridge_dropped_blocks: Arc<AtomicU64>,
    /// Most-recent linearity step dispatched via `set_gain` /
    /// `set_gain_by_index`; `None` until the first dispatch so
    /// `start()` can fall back to [`FIRST_TIME_LINEARITY_STEP`].
    /// Remembered across stop/start like the RTL source's
    /// `last_tuner_gain_tenths_db` (#626 regression contract).
    last_linearity_step: Option<u8>,
    /// Most-recent gain mode (`Some(true)` = manual). Manual is the
    /// default: composite linearity gain applied, per-stage AGCs off.
    last_gain_manual: Option<bool>,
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
            device_serial: None,
            sample_rate: DEFAULT_SAMPLE_RATES[0],
            frequency: 100_000_000.0,
            sample_rates: DEFAULT_SAMPLE_RATES.to_vec(),
            blocks: None,
            current: None,
            stream_dead: Arc::new(AtomicBool::new(false)),
            bridge_dropped_blocks: Arc::new(AtomicU64::new(0)),
            last_linearity_step: None,
            last_gain_manual: None,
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

    /// A requested serial must identify exactly one board. A failed scan,
    /// claim or identity check must never degrade to first available.
    fn open_selected(&self) -> Result<Device, SourceError> {
        match self.device_serial {
            Some(serial) => Device::open_verified(Some(serial))
                .map(|(device, _)| device)
                .map_err(|e| {
                    SourceError::OpenFailed(format!(
                        "Airspy {}: {e}. Check the Airspy Unit selection.",
                        format_device_serial(serial)
                    ))
                }),
            None => Device::open().map_err(|e| SourceError::OpenFailed(e.to_string())),
        }
    }

    fn open_and_configure(&mut self) -> Result<Session<Device>, SourceError> {
        let mut device = self.open_selected()?;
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

        let hardware_hz = self.hardware_freq_hz(self.frequency)?;
        device.set_freq(hardware_hz).map_err(|e| {
            SourceError::TuneFailed(format!("{:.3} MHz: {e}", self.frequency / HERTZ_PER_MHZ))
        })?;

        self.apply_gain_state(&device)?;
        // Remember the effective state so later mode flips replay the
        // same values (mirrors the RTL source's start() contract).
        self.last_gain_manual = Some(self.last_gain_manual.unwrap_or(true));
        if self.last_linearity_step.is_none() {
            self.last_linearity_step = Some(FIRST_TIME_LINEARITY_STEP);
        }

        let mut session = Session::new(device, self.device_serial);
        session.set_bias(self.bias_tee)?;
        Ok(session)
    }

    /// Translate a display frequency to the hardware tune target by
    /// adding the upconverter offset. Errors (rather than wrapping)
    /// when the sum leaves the u32 Hz domain — a misconfigured offset
    /// must not silently tune 4 GHz away. Per issue #848 phase 4.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "hardware frequencies are range checked before conversion to u32 Hz"
    )]
    fn hardware_freq_hz(&self, display_hz: f64) -> Result<u32, SourceError> {
        let hw = display_hz + self.converter_offset_hz;
        if !(0.0..=f64::from(u32::MAX)).contains(&hw) {
            return Err(SourceError::TuneFailed(format!(
                "{:.3} MHz with converter offset {:.3} MHz is outside the tunable range",
                display_hz / HERTZ_PER_MHZ,
                self.converter_offset_hz / HERTZ_PER_MHZ
            )));
        }
        Ok(hw as u32)
    }

    /// Apply the remembered gain state to an open device: manual mode
    /// programs the composite linearity gain (which itself disables
    /// both per-stage AGCs); auto mode enables LNA + mixer AGC.
    fn apply_gain_state(&self, device: &Device) -> Result<(), SourceError> {
        let manual = self.last_gain_manual.unwrap_or(true);
        let step = self
            .last_linearity_step
            .unwrap_or(FIRST_TIME_LINEARITY_STEP);
        if manual {
            device
                .set_linearity_gain(step)
                .map_err(|e| SourceError::OpenFailed(format!("set_linearity_gain: {e}")))?;
        } else {
            device
                .set_lna_agc(true)
                .and_then(|()| device.set_mixer_agc(true))
                .map_err(|e| SourceError::OpenFailed(format!("enable AGC: {e}")))?;
        }
        tracing::info!(manual, step, "AirspySource: gain state applied");
        Ok(())
    }
}

/// Bridge one delivered transfer into the block channel. Runs on the
/// driver's consumer thread; must never block, so a full channel
/// drops the block and bumps the drop counter. Returns the
/// keep-streaming flag.
fn bridge_transfer(
    tx: &SyncSender<Vec<f32>>,
    samples: &Samples<'_>,
    driver_dropped: u64,
    bridge_dropped: &AtomicU64,
) -> bool {
    let Samples::Float32(block) = samples else {
        // Unreachable: the sample type is latched to Float32Iq before
        // start_rx. Stop the stream rather than feed garbage.
        tracing::error!("AirspySource: non-Float32 block despite Float32Iq latch");
        return false;
    };
    if driver_dropped > 0 {
        tracing::warn!(driver_dropped, "Airspy driver ring dropped samples");
    }
    match tx.try_send(block.to_vec()) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => {
            let total = bridge_dropped.fetch_add(1, Ordering::Relaxed) + 1;
            if total.is_power_of_two() {
                // Log at 1, 2, 4, 8, ... so a sustained stall is
                // visible without flooding at ~16 blocks/s.
                tracing::warn!(
                    total_dropped_blocks = total,
                    "AirspySource: DSP behind — dropping block at bridge"
                );
            }
            true
        }
        Err(TrySendError::Disconnected(_)) => false,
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
        "Airspy"
    }

    fn start(&mut self) -> Result<(), SourceError> {
        tracing::info!(
            sample_rate = self.sample_rate,
            frequency_hz = self.frequency,
            last_step = ?self.last_linearity_step,
            bias_tee = self.bias_tee,
            "AirspySource::start: opening device"
        );
        if self.device.is_some() {
            return Err(SourceError::AlreadyRunning);
        }
        let mut session = self.open_and_configure()?;

        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<f32>>(BLOCK_CHANNEL_BOUND);
        // Fresh per-session state: if a previous `stop_rx` failed,
        // its callback may still hold clones of the old Arcs — it
        // must not be able to flag the NEW stream dead or pollute
        // its drop counter. Per CR round 1 on PR #850.
        self.stream_dead = Arc::new(AtomicBool::new(false));
        self.bridge_dropped_blocks = Arc::new(AtomicU64::new(0));
        let stream_dead = Arc::clone(&self.stream_dead);
        let bridge_dropped = Arc::clone(&self.bridge_dropped_blocks);
        if let Err(error) = session.device.start_rx(move |transfer| {
            let keep = bridge_transfer(
                &tx,
                &transfer.samples,
                transfer.dropped_samples,
                &bridge_dropped,
            );
            if !keep {
                stream_dead.store(true, Ordering::Release);
            }
            keep
        }) {
            let cleanup = session
                .shutdown()
                .err()
                .map_or_default(|e| format!(". {e}"));
            return Err(SourceError::OpenFailed(format!(
                "start_rx: {error}{cleanup}"
            )));
        }

        self.blocks = Some(rx);
        self.current = None;
        self.device = Some(session);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), SourceError> {
        self.blocks = None;
        self.current = None;
        self.device.take().map_or(Ok(()), Session::shutdown)
    }

    fn tune(&mut self, frequency_hz: f64) -> Result<(), SourceError> {
        // Control requests are safe mid-stream (`set_freq` is `&self`
        // vendor traffic, independent of the bulk endpoint). Commit
        // only after the driver accepted; with no device open,
        // remember for `start()` (same contract as RTL, #742).
        let hardware_hz = self.hardware_freq_hz(frequency_hz)?;
        if let Some(Session { device, .. }) = &self.device {
            device.set_freq(hardware_hz).map_err(|e| {
                SourceError::TuneFailed(format!("{:.3} MHz: {e}", frequency_hz / HERTZ_PER_MHZ))
            })?;
        }
        self.frequency = frequency_hz;
        Ok(())
    }

    fn sample_rates(&self) -> &[f64] {
        &self.sample_rates
    }

    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn set_sample_rate(&mut self, rate: f64) -> Result<(), SourceError> {
        if let Some(Session { device, .. }) = &self.device {
            let (index, _) = nearest_rate_entry(&self.sample_rates, rate)
                .ok_or_else(|| SourceError::InvalidParameter("empty rate table".into()))?;
            let applied = device
                .select_samplerate(index)
                .map_err(|e| SourceError::InvalidParameter(e.to_string()))?;
            self.sample_rate = f64::from(applied);
        } else {
            // No device to validate against yet — accept verbatim;
            // `start()` clamps to the firmware table.
            self.sample_rate = rate;
        }
        Ok(())
    }

    fn read_samples(&mut self, output: &mut [Complex]) -> Result<usize, SourceError> {
        let rx = self.blocks.as_ref().ok_or(SourceError::NotRunning)?;
        if self.stream_dead.load(Ordering::Acquire) {
            return Err(SourceError::ReadFailed("Airspy stream ended".to_string()));
        }
        // Refill the working block from the channel when drained.
        if self.current.is_none() {
            match rx.try_recv() {
                Ok(samples) => {
                    self.current = Some(PendingBlock {
                        samples,
                        consumed: 0,
                    });
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(0),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err(SourceError::ReadFailed("Airspy stream ended".to_string()));
                }
            }
        }
        let Some(block) = self.current.as_mut() else {
            return Ok(0);
        };
        let count = convert_samples(&block.samples[block.consumed..], output);
        block.consumed += count * 2;
        // A trailing odd f32 can never form an IQ pair; count the
        // block drained once every whole pair is out (consumer-side
        // guard mirroring the RTL slot logic, #742/#785).
        if block.consumed + block.samples.len() % 2 >= block.samples.len() {
            self.current = None;
        }
        Ok(count)
    }

    fn set_gain(&mut self, gain_tenths: i32) -> Result<(), SourceError> {
        let step = linearity_step_from_tenths(gain_tenths);
        let device_open = self.device.is_some();
        tracing::info!(
            gain_tenths,
            step,
            device_open,
            "AirspySource::set_gain dispatch (linearity step)"
        );
        // Remember even when closed so `start()` replays the user's
        // choice instead of the first-time default (#626 contract).
        self.last_linearity_step = Some(step);
        if let Some(Session { device, .. }) = &self.device {
            device
                .set_linearity_gain(step)
                .map_err(|e| SourceError::InvalidParameter(e.to_string()))?;
        }
        Ok(())
    }

    fn set_gain_mode(&mut self, manual: bool) -> Result<(), SourceError> {
        let device_open = self.device.is_some();
        tracing::info!(manual, device_open, "AirspySource::set_gain_mode dispatch");
        self.last_gain_manual = Some(manual);
        if let Some(Session { device, .. }) = &self.device {
            if manual {
                // Composite gain write disables both AGCs itself.
                let step = self
                    .last_linearity_step
                    .unwrap_or(FIRST_TIME_LINEARITY_STEP);
                device
                    .set_linearity_gain(step)
                    .map_err(|e| SourceError::InvalidParameter(e.to_string()))?;
            } else {
                device
                    .set_lna_agc(true)
                    .and_then(|()| device.set_mixer_agc(true))
                    .map_err(|e| SourceError::InvalidParameter(e.to_string()))?;
            }
        }
        Ok(())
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
            session.set_bias(enabled)?;
        } else if enabled && self.device_serial.is_none_or(|sn| sn == 0) {
            return Err(SourceError::NotRunning);
        }
        self.bias_tee = enabled && self.device_serial.is_some();
        Ok(())
    }

    fn set_converter_offset(&mut self, offset_hz: f64) -> Result<(), SourceError> {
        let device_open = self.device.is_some();
        tracing::info!(
            offset_hz,
            device_open,
            "AirspySource::set_converter_offset dispatch"
        );
        // Commit-or-rollback: a rejected offset must not be retained,
        // or every later tune and restart fails until another offset
        // is set. With a device open the live retune validates (and
        // driver errors also roll back); closed, validate against the
        // current display frequency the same way `tune` would. Per CR
        // round 2 on PR #851.
        let previous_offset_hz = self.converter_offset_hz;
        self.converter_offset_hz = offset_hz;
        let result = if self.device.is_some() {
            let display = self.frequency;
            self.tune(display)
        } else {
            self.hardware_freq_hz(self.frequency).map(|_| ())
        };
        if let Err(e) = result {
            self.converter_offset_hz = previous_offset_hz;
            // A failed driver tune can leave the hardware reset to
            // DC while the source still reports the old state.
            // Best-effort restore the previous hardware target (the
            // rolled-back offset recomputes it exactly); validation
            // failures never reached the driver, where this retune
            // is a harmless no-op re-program. Keep the original
            // error. Per CR round 3 on PR #851.
            if self.device.is_some()
                && let Err(restore) = self.tune(self.frequency)
            {
                tracing::warn!(
                    error = %restore,
                    "failed to restore hardware tune after rejected converter offset"
                );
            }
            return Err(e);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
