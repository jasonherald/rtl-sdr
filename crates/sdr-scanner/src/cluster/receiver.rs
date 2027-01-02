//! One settled window, one selected VFO, one decision for both PCM consumers.

use super::change::Changes;
use super::{
    ClusterDetector, ClusterSelector, DetectorError, GateReport, PathChange, ScanCluster,
    Selection, SelectionError,
};
use crate::ScannerChannel;
use crate::quiet_levels::QuietLevels;
use sdr_dsp::tone_detect::CTCSS_DEFAULT_THRESHOLD;
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::{DeemphasisMode, RadioError};
use sdr_types::{Complex, DspError, Stereo};
use std::sync::Arc;

mod clock;
mod levels;
mod onset;
mod path;
use clock::AudioClock;
use levels::Levels;
use onset::{Decision, PreRoll};
use path::{Path, output_len};

const AUDIO_RATE: f64 = sdr_dsp::tone_detect::CTCSS_SAMPLE_RATE_HZ as f64;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClusterSquelch {
    Disabled,
    Manual(f32),
    Auto(AutoStart),
}

/// What auto-squelch starts from on a channel that has just been found, which
/// is while a call is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoStart {
    /// It settles on what it hears. For a receiver that controls its gain by
    /// itself: a level from before is of another gain. Range Search does so in
    /// either case.
    Settle,
    /// It knows how loud the channel was before the call, as the detector
    /// measured it. Until that is known, it settles.
    Remember,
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
    /// Only if auto-squelch is to start with them.
    levels: Option<Levels>,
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
    ///
    /// It has no levels from before: those belong to a scan of several
    /// windows, [`ClusterRotation`](super::ClusterRotation). So
    /// auto-squelch settles here, also with [`AutoStart::Remember`].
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
            levels: None,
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

    /// Learn how loud the channels of this window are in `table`, which the
    /// scan carries from window to window.
    pub(super) fn set_levels(&mut self, table: QuietLevels) {
        self.levels = Some(Levels::new(table, &self.channels, &self.detector));
    }

    pub(super) fn take_levels(&mut self) -> Option<QuietLevels> {
        self.levels.take().map(Levels::into_table)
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
    /// During a fresh probe with a squelch that knows its level, up to three
    /// intervals can be deferred. They are released together on confirmation, or as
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
        let (end_sample, selection) = self.look(gates)?;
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

    /// Give the interval to the detector, and take its channels from there.
    fn look(&mut self, gates: Option<GateReport>) -> Result<(u64, Selection), ReceiveError> {
        let mut frame = None;
        self.detector.push(&self.input, |end, activity| {
            frame = Some((end, self.selector.update(end, activity, gates)));
        })?;
        if let Some(levels) = &mut self.levels {
            levels.observe(&self.detector);
        }
        let (end_sample, selection) = frame.ok_or(SelectionError::StaleFrame)?;
        Ok((end_sample, selection?))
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
                remembered: path.is_some_and(|path| path.remembered),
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
        if selection.selected != self.current.selected {
            self.change_path(selection.selected)?;
        }
        if self.current.selected.is_none()
            && let Some(path) = &self.path
            && selection.selected.is_some()
            // A squelch that has to settle first cannot confirm an onset.
            && path.radio.if_chain().squelch_ready()
        {
            self.onset.start(&self.detector, path.index);
        }
        self.current = selection;
        Ok(())
    }

    fn change_path(&mut self, selected: Option<usize>) -> Result<(), ReceiveError> {
        if let (Some(path), Some(levels)) = (&mut self.path, &mut self.levels) {
            path.end_visit(&mut levels.table);
        }
        // The untouched first path can be the one that is wanted.
        if self.path.as_ref().map(|p| p.index) != selected {
            let (center, config) = (self.center_hz, self.config);
            let new = |i: usize| Path::new(i, &self.channels[i], center, &self.detector, config);
            self.path = selected.map(new).transpose()?;
            if self.capture_tones {
                self.enable_ctcss_tap();
            }
        }
        if let (Some(path), Some(levels)) = (&mut self.path, &self.levels) {
            path.begin_visit(&levels.table);
        }
        Ok(())
    }
}
