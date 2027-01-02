//! One settled window, one selected VFO, one decision for both PCM consumers.

use super::change::Changes;
use super::{
    ClusterDetector, ClusterSelector, DetectorError, GateReport, PathChange, ScanCluster,
    Selection, SelectionError,
};
use crate::ScannerChannel;
use sdr_dsp::channel::RxVfo;
use sdr_dsp::tone_detect::CTCSS_DEFAULT_THRESHOLD;
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::{DeemphasisMode, RadioError, RadioModule, af_chain::CtcssMode};
use sdr_types::{Complex, DemodMode, DspError, Stereo};
use std::sync::Arc;

mod onset;
use onset::{Decision, PreRoll};

const AUDIO_RATE: f64 = sdr_dsp::tone_detect::CTCSS_SAMPLE_RATE_HZ as f64;
const RESAMPLER_MARGIN: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClusterSquelch {
    Disabled,
    Manual(f32),
    Auto,
}

/// Immutable receive settings for a single scan snapshot. Voice overrides
/// inherit the device setting independently for each bookmark.
#[derive(Debug, Clone, Copy)]
pub struct ClusterConfig {
    pub squelch: ClusterSquelch,
    pub device_voice: VoiceSquelchMode,
    pub ctcss_threshold: f32,
    pub priority_interruption: bool,
    pub software_agc: bool,
    pub high_pass: bool,
    pub deemphasis: DeemphasisMode,
    pub notch_hz: Option<f32>,
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            squelch: ClusterSquelch::Disabled,
            device_voice: VoiceSquelchMode::Off,
            ctcss_threshold: CTCSS_DEFAULT_THRESHOLD,
            priority_interruption: false,
            software_agc: false,
            high_pass: false,
            deemphasis: DeemphasisMode::None,
            notch_hz: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReceiveError {
    #[error(transparent)]
    Detector(#[from] DetectorError),
    #[error(transparent)]
    Selection(#[from] SelectionError),
    #[error(transparent)]
    Dsp(#[from] DspError),
    #[error(transparent)]
    Radio(#[from] RadioError),
    #[error("Invalid cluster squelch configuration")]
    InvalidGate,
    #[error("Invalid IQ samples in the cluster stream")]
    InvalidSamples,
}

/// A completed interval. `end_sample` is the original IQ boundary.
/// The selection is the decision at release, which can follow the
/// captured interval when a fresh call has just been confirmed. Only
/// `audible` identifies the owner of the enclosed stereo 48 kHz audio.
/// When absent the speaker gets silence and transcription gets no speech.
pub struct ClusterBlock<'a> {
    pub end_sample: u64,
    /// Mean squared complex amplitude at the audible VFO output.
    pub if_power: Option<f32>,
    pub selection: Selection,
    pub audible: Option<usize>,
    pub audio: &'a [Stereo],
    /// Continuous confirmed audio only, before the speaker high-pass filter.
    /// Empty while probing, releasing pre-roll or when identification is off.
    pub tone_audio: &'a [f32],
    /// What this interval changed, in order, for the log.
    pub changes: &'a [PathChange],
}

/// Consumes the same post-decimation, inversion-corrected samples as
/// the frontend's VFO. No source handle or retuning on bookmark changes.
/// Partial intervals and samples skipped by the FFT still reach the
/// demodulator in order. Only changes of path construct new filters.
pub struct ClusterReceiver {
    detector: ClusterDetector,
    selector: ClusterSelector,
    channels: Arc<[ScannerChannel]>,
    config: ClusterConfig,
    center_hz: u64,
    current: Selection,
    path: Option<Path>,
    input: Vec<Complex>,
    audio: Vec<Stereo>,
    clock: AudioClock,
    onset: PreRoll,
    capture_tones: bool,
    /// Not told yet. An interval that is held back keeps its changes.
    changes: Changes<PathChange>,
}

impl ClusterReceiver {
    /// Use a confirmed center and effective sample rate. Discard this
    /// receiver on a geometry, profile or membership change.
    pub fn new(
        channels: &[ScannerChannel],
        window: &ScanCluster,
        center_hz: u64,
        rate: f64,
        config: ClusterConfig,
    ) -> Result<Self, ReceiveError> {
        Self::from_snapshot(channels.into(), window, center_hz, rate, config)
    }

    pub(super) fn from_snapshot(
        channels: Arc<[ScannerChannel]>,
        window: &ScanCluster,
        center_hz: u64,
        rate: f64,
        config: ClusterConfig,
    ) -> Result<Self, ReceiveError> {
        Self::with_reference_span(channels, window, center_hz, rate, config, None)
    }

    pub(crate) fn with_reference_span(
        channels: Arc<[ScannerChannel]>,
        window: &ScanCluster,
        center_hz: u64,
        rate: f64,
        config: ClusterConfig,
        span_hz: Option<u32>,
    ) -> Result<Self, ReceiveError> {
        let detector =
            ClusterDetector::with_reference_span(&channels, window, center_hz, rate, span_hz)?;
        let mut selector = ClusterSelector::new(&channels, &detector, config.device_voice)?
            .with_priority_interruption(config.priority_interruption);
        if matches!(config.squelch, ClusterSquelch::Manual(level) if !level.is_finite())
            || !(config.ctcss_threshold > 0.0 && config.ctcss_threshold <= 1.0)
            || config.device_voice.validate().is_err()
            || config.notch_hz.is_some_and(|hz| !hz.is_finite())
        {
            return Err(ReceiveError::InvalidGate);
        }
        selector.set_squelch_active(config.squelch != ClusterSquelch::Disabled);
        let input = Vec::with_capacity(detector.stride);
        let silence = output_len(detector.stride, AUDIO_RATE, rate);
        // Validate the shared IF and resampling ratio at setup. Keep the
        // untouched first path ready for a possible first nomination.
        let first = window.channel_indices[0];
        let path = Path::new(first, &channels[first], center_hz, &detector, config)?;
        let frames = path
            .radio
            .max_output_samples(path.baseband.len())
            .max(silence);
        Ok(Self {
            detector,
            selector,
            channels,
            config,
            center_hz,
            current: Selection::default(),
            path: Some(path),
            input,
            audio: vec![Stereo::default(); frames],
            clock: AudioClock {
                phase: 0.0,
                rate,
                frames,
            },
            onset: PreRoll::new(frames),
            capture_tones: false,
            changes: Changes::new_const(),
        })
    }

    // A read can finish a partially filled interval with its first
    // sample. Later boundaries are at least one nominal stride apart.
    pub(super) fn max_intervals(rate: f64, pairs: usize) -> usize {
        pairs
            .div_ceil(ClusterDetector::nominal_stride(rate))
            .saturating_add(onset::HISTORY)
    }

    /// Request a pre-filter tap for passive identification. Only a
    /// continuing audible owner can supply samples to the caller.
    pub fn enable_ctcss_tap(&mut self) {
        self.capture_tones = true;
        if let Some(path) = &mut self.path {
            path.radio.af_chain_mut().enable_ctcss_tap();
        }
    }

    /// Upper bound for one output interval, including resampler headroom.
    #[must_use]
    pub fn max_audio_frames(&self) -> usize {
        self.audio.len()
    }

    /// Space for a contiguous read plus any deferred opening intervals.
    pub fn max_frames_per_read(&self, pairs: usize) -> usize {
        self.max_audio_frames().saturating_mul(
            pairs
                .div_ceil(self.detector.stride)
                .saturating_add(onset::HISTORY),
        )
    }

    /// Discard the entire partial interval, path and all gate history.
    pub fn reset(&mut self) {
        self.detector.reset();
        self.selector.reset();
        self.onset.reset();
        self.current = Selection::default();
        self.path = None;
        self.input.clear();
        self.audio.fill(Stereo::default());
        self.clock.phase = 0.0;
        self.changes.clear();
    }

    /// Bind a fresh local-index detector snapshot to the directed visit.
    /// An unrelated bookmark must never supply priority, gates or timing.
    pub(crate) fn start_sweep(
        &mut self,
        settings: crate::range::RangeSettings,
        frequencies: &[u64],
        first: usize,
        skipped: &std::collections::BTreeSet<u64>,
    ) -> bool {
        if self.config.squelch == ClusterSquelch::Disabled
            || self.config.priority_interruption
            || self.detector.activity.len() != frequencies.len()
            || self.channels.len() != frequencies.len()
            || self.channels.iter().enumerate().any(|(i, ch)| {
                self.detector.activity[i].channel_index != i
                    || ch.frequency_hz() != frequencies[i]
                    || ch.bandwidth.to_bits() != f64::from(settings.bandwidth_hz).to_bits()
                    || ch.dwell_ms != settings.dwell_ms
                    || ch.hang_ms != settings.hang_ms
                    || ch.ctcss.is_some()
                    || ch.voice_squelch.is_some()
                    || ch.priority != 0
            })
        {
            return false;
        }
        self.reset();
        self.selector
            .start_sweep(first, |slot| skipped.contains(&frequencies[slot]));
        true
    }

    #[cfg(test)]
    pub(crate) fn test_frame<const N: usize>(
        &mut self,
        end: u64,
        candidates: [bool; N],
        open: Option<bool>,
    ) -> Selection {
        let activity: [_; N] = std::array::from_fn(|channel_index| super::ChannelActivity {
            channel_index,
            candidate: candidates[channel_index],
        });
        let gate =
            open.map(|on| GateReport::test_nfm(self.current.selected.expect("selected path"), on));
        self.current = self
            .selector
            .update(end, &activity, gate)
            .expect("fresh detector frame");
        self.current
    }

    pub(crate) fn set_pin(&mut self, pin: bool) {
        self.selector.set_pin(pin);
    }

    pub(crate) fn skip(&mut self) {
        self.selector.skip();
        self.onset.reset();
        self.current = Selection::default();
        self.path = None;
    }

    /// Process any number of intervals from a contiguous, settled stream.
    /// During a fresh manual-squelch probe up to three intervals can
    /// be deferred. They are released together on confirmation, or as
    /// silence on rejection. A closing interval always remains muted.
    /// On error the receiver is reset. Discard any earlier queued output
    /// at a stream boundary before accepting a new generation.
    pub fn push(
        &mut self,
        iq: &[Complex],
        mut emit: impl FnMut(ClusterBlock<'_>),
    ) -> Result<(), ReceiveError> {
        self.push_until(iq, |block| {
            emit(block);
            false
        })?;
        Ok(())
    }

    // End a visit at the exact detector interval boundary. The remainder
    // of this read came from the old center and cannot start the next one.
    pub(crate) fn push_until(
        &mut self,
        mut iq: &[Complex],
        mut emit: impl FnMut(ClusterBlock<'_>) -> bool,
    ) -> Result<bool, ReceiveError> {
        if iq.iter().any(|s| !s.re.is_finite() || !s.im.is_finite()) {
            self.reset();
            return Err(ReceiveError::InvalidSamples);
        }
        while !iq.is_empty() {
            let size = self.detector.next_interval();
            let n = iq.len().min(size - self.input.len());
            self.input.extend_from_slice(&iq[..n]);
            iq = &iq[n..];
            if self.input.len() == size {
                let stop = match self.process_interval(&mut emit) {
                    Ok(stop) => stop,
                    Err(error) => {
                        self.reset();
                        return Err(error);
                    }
                };
                self.input.clear();
                if stop {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn process_interval(
        &mut self,
        emit: &mut impl FnMut(ClusterBlock<'_>) -> bool,
    ) -> Result<bool, ReceiveError> {
        let previous = self.current;
        let mut count = 0;
        let mut power = 0.0;
        let mut gates = None;
        if let (Some(path), Some(_)) = (&mut self.path, previous.selected) {
            (count, power) = path.process(&self.input, &mut self.audio)?;
            if count > 0 {
                gates = Some(GateReport::from_radio(path.index, &path.radio));
            }
        }
        let mut frame = None;
        self.detector.push(&self.input, |end, activity| {
            frame = Some((end, self.selector.update(end, activity, gates)));
        })?;
        let (end_sample, selection) = frame.ok_or(SelectionError::StaleFrame)?;
        let selection = selection?;
        let decision = self.onset.check(&self.detector, &mut self.selector, gates);
        let confirmed = decision.confirmed();
        self.note_changes(gates.is_some());
        self.select_path(confirmed.unwrap_or(selection))?;
        let audible = self
            .current
            .audible
            .filter(|&index| count > 0 && (previous.audible == Some(index) || confirmed.is_some()));
        if matches!(decision, Decision::Hold) {
            self.onset
                .hold(end_sample, self.current, power, &self.audio[..count]);
            return Ok(false);
        }
        self.onset
            .release(confirmed, &mut self.clock, self.detector.stride, emit);
        count = self.clock.advance(self.input.len(), audible.map(|_| count));
        if audible.is_none() {
            self.audio[..count].fill(Stereo::default());
        }
        let changes = std::mem::take(&mut self.changes);
        Ok(emit(ClusterBlock {
            end_sample,
            if_power: audible.map(|_| power),
            selection: self.current,
            audible,
            audio: &self.audio[..count],
            tone_audio: self.tone_audio(previous.audible, audible),
            changes: &changes,
        }))
    }

    /// Call before the path changes: the squelch is still that of the
    /// channel that a change is about, if the path had samples of it.
    fn note_changes(&mut self, processed: bool) {
        for change in self.selector.take_changes() {
            let path = self.path.as_ref();
            let path = path.filter(|path| processed && path.index == change.index);
            let change = PathChange {
                freq_hz: self.channels[change.index].frequency_hz(),
                to: change.to,
                reason: change.reason,
                was_heard: change.was_heard,
                gate: path.map(|path| path.radio.if_chain().squelch_diagnostic()),
            };
            // For the log alone, so one too many is not an error.
            let _ = self.changes.try_push(change);
        }
    }

    fn tone_audio(&self, previous: Option<usize>, audible: Option<usize>) -> &[f32] {
        self.path
            .as_ref()
            .filter(|path| audible == Some(path.index) && previous == audible)
            .map_or(&[], |path| path.radio.af_chain().ctcss_tap())
    }

    fn select_path(&mut self, selection: Selection) -> Result<(), ReceiveError> {
        if self.current.selected.is_none()
            && let Some(index) = selection.selected
            && matches!(self.config.squelch, ClusterSquelch::Manual(_))
        {
            self.onset.start(&self.detector, index);
        }
        if selection.selected != self.current.selected
            && self.path.as_ref().map(|p| p.index) != selection.selected
        {
            self.path = selection
                .selected
                .map(|index| {
                    Path::new(
                        index,
                        &self.channels[index],
                        self.center_hz,
                        &self.detector,
                        self.config,
                    )
                })
                .transpose()?;
            if self.capture_tones {
                self.enable_ctcss_tap();
            }
        }
        self.current = selection;
        Ok(())
    }
}

// Advance once per released interval, including rejected pre-roll.
// Deferred intervals always span one full detector stride.
struct AudioClock {
    phase: f64,
    rate: f64,
    frames: usize,
}

impl AudioClock {
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn advance(&mut self, pairs: usize, audible_frames: Option<usize>) -> usize {
        self.phase += pairs as f64 * AUDIO_RATE;
        // An IF decimator can defer a sample across a block boundary.
        // Count actual PCM during a call and reconcile any remainder in
        // silence, even if a handoff discards that decimator's history.
        let frames = audible_frames.unwrap_or_else(|| {
            let due = (self.phase / self.rate).floor() as usize;
            due.min(self.frames)
        });
        self.phase -= frames as f64 * self.rate;
        frames
    }
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn output_len(n: usize, out_rate: f64, in_rate: f64) -> usize {
    (n as f64 * out_rate / in_rate).ceil() as usize + RESAMPLER_MARGIN
}

struct Path {
    index: usize,
    vfo: RxVfo,
    radio: RadioModule,
    baseband: Vec<Complex>,
}

impl Path {
    fn new(
        index: usize,
        ch: &ScannerChannel,
        center_hz: u64,
        detector: &ClusterDetector,
        config: ClusterConfig,
    ) -> Result<Self, ReceiveError> {
        // Subtract before conversion for RF precision.
        let delta = i128::from(ch.frequency_hz()) - i128::from(center_hz);
        let offset =
            i32::try_from(delta).map_err(|_| DetectorError::UnsupportedChannel { index })?;
        let mut radio = RadioModule::new(AUDIO_RATE)?;
        radio.set_mode(DemodMode::Nfm)?;
        let rate = detector.sample_rate_hz;
        let if_rate = radio.demod_config().if_sample_rate;
        radio.set_input_sample_rate(if_rate)?;
        radio.set_bandwidth(ch.bandwidth);
        match config.squelch {
            ClusterSquelch::Disabled => radio.set_squelch_enabled(false),
            ClusterSquelch::Manual(level) => {
                radio.set_squelch(level);
                radio.set_squelch_enabled(true);
            }
            ClusterSquelch::Auto => radio.set_auto_squelch_enabled(true),
        }
        radio.set_software_agc_enabled(config.software_agc);
        radio.set_high_pass_enabled(config.high_pass);
        radio.set_deemp_mode(config.deemphasis)?;
        if let Some(hz) = config.notch_hz {
            radio.set_notch_frequency(hz);
            radio.set_notch_enabled(true);
        }
        radio.set_ctcss_threshold(config.ctcss_threshold)?;
        radio.set_ctcss_mode(ch.ctcss.unwrap_or(CtcssMode::Off))?;
        radio.set_voice_squelch_mode(ch.voice_squelch.unwrap_or(config.device_voice))?;
        Ok(Self {
            index,
            vfo: RxVfo::new(rate, if_rate, ch.bandwidth, f64::from(offset))?,
            radio,
            baseband: vec![Complex::default(); output_len(detector.stride, if_rate, rate)],
        })
    }

    #[allow(clippy::cast_precision_loss, reason = "one bounded NFM IF interval")]
    fn process(
        &mut self,
        iq: &[Complex],
        audio: &mut [Stereo],
    ) -> Result<(usize, f32), ReceiveError> {
        let n = self.vfo.process(iq, &mut self.baseband)?;
        if n == 0 {
            return Ok((0, 0.0));
        }
        let power = self.baseband[..n]
            .iter()
            .map(|s| s.re.mul_add(s.re, s.im * s.im))
            .sum::<f32>()
            / n as f32;
        let count = self.radio.process(&self.baseband[..n], audio)?;
        let gate = self.radio.if_chain();
        if gate.squelch_ready() && !gate.squelch_open() {
            self.radio.af_chain_mut().reset_squelch_history();
        }
        Ok((count, power))
    }
}
