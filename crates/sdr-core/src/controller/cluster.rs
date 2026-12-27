//! One confirmed local receiver window at a time. The manual VFO and radio
//! settings remain parked while the cluster receiver owns the audio path.

use super::{DspState, DspToUi, SourceType, UiToDsp, audio, mpsc, source, stop_source};
use crate::messages::{ClusterEvent, ClusterSpeech, ClusterWindowRequest, IqLoss};
use sdr_scanner::cluster::{
    ClusterBlock, ClusterConfig, ClusterLimits, ClusterRotation, ClusterSquelch,
};
use sdr_types::SourceError;
use std::ops::RangeInclusive;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Continuity {
    Airspy(IqLoss),
    Rtl(u64),
}

pub(super) struct Session {
    rotation: ClusterRotation,
    home: f64,
    base: u64,
    events: mpsc::Sender<ClusterEvent>,
    speech: Option<mpsc::SyncSender<ClusterSpeech>>,
    owner: Option<usize>,
    end: u64,
    settle: usize,
    continuity: Continuity,
}

fn profile(state: &DspState, priority_interruption: bool) -> ClusterConfig {
    let radio = &state.radio;
    let gate = radio.if_chain();
    let squelch = if gate.auto_squelch_enabled() {
        ClusterSquelch::Auto
    } else if gate.squelch_enabled() {
        ClusterSquelch::Manual(gate.squelch_level())
    } else {
        ClusterSquelch::Disabled
    };
    ClusterConfig {
        squelch,
        device_voice: radio.voice_squelch_mode(),
        ctcss_threshold: radio.ctcss_threshold(),
        software_agc: radio.software_agc_preference(),
        high_pass: radio.high_pass_preference(),
        deemphasis: radio.deemphasis_mode(),
        notch_hz: radio
            .af_chain()
            .notch_enabled()
            .then(|| radio.af_chain().notch_frequency()),
        priority_interruption,
    }
}

// The source applies the converter offset before validating the device's
// u32 range. Here both sides refer to exact integer Hz on the display axis.
#[allow(clippy::cast_precision_loss, reason = "bounded to exact f64 integers")]
fn same_display_center(current: f64, requested: u64) -> bool {
    const MAX_EXACT_HZ: u64 = 1 << f64::MANTISSA_DIGITS;
    requested <= MAX_EXACT_HZ && current.to_bits() == (requested as f64).to_bits()
}

fn check_source(state: &DspState, request: &ClusterWindowRequest) -> Result<(), String> {
    if !state.running || state.source_id != request.source_id {
        return Err("Cluster scan needs the current live receiver".into());
    }
    let source = state.source.as_ref().ok_or("Receiver unavailable")?;
    match state.source_type {
        SourceType::Airspy => {}
        SourceType::RtlSdr if source.read_segment().is_some() => {}
        _ => return Err("No verified IQ boundary. Use sequential scanning on this source.".into()),
    }
    let rate = source.sample_rate();
    if !rate.is_finite()
        || rate.to_bits() != state.sample_rate.to_bits()
        || state.frontend.sample_rate().to_bits() != state.sample_rate.to_bits()
    {
        return Err("Receiver sample rate is unverified".into());
    }
    if !same_display_center(state.center_freq, request.center_hz) {
        return Err("Receiver center changed".into());
    }
    check_ownership(state)
}

fn check_ownership(state: &DspState) -> Result<(), String> {
    if state.scanner_active()
        || state.acars_pre_lock.is_some()
        || state.orbcomm_enabled
        || state.wefax_handoff.is_some()
        || state.wefax_image.is_some()
        || state.sstv_image.is_some()
        || state.lrpt_image.is_some()
        || audio::recording_active(state)
        || state.transcription_tx.is_some()
        || state.audio_tap_tx.is_some()
    {
        return Err("Receiver, recording or audio tap already in use".into());
    }
    if state.radio.if_chain().fm_if_nr_enabled() {
        return Err("Cluster scan cannot use FM IF noise reduction yet (#1120)".into());
    }
    Ok(())
}

// The caller supplies the tuner-specific limits. Also check every planned
// center against the local adapters' integer-Hz converter arithmetic.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn legal_centers(
    offset: f64,
    requested: RangeInclusive<u64>,
) -> Result<RangeInclusive<u64>, String> {
    const MAX_EXACT: u64 = 1 << f64::MANTISSA_DIGITS;
    if !offset.is_finite() || offset.fract() != 0.0 || offset > f64::from(u32::MAX) {
        return Err("Invalid cluster converter offset".into());
    }
    let min = (*requested.start()).max((-offset).max(0.0) as u64);
    let max = (*requested.end())
        .min(MAX_EXACT)
        .min((f64::from(u32::MAX) - offset) as u64);
    if min > max {
        return Err("No legal cluster center after converter correction".into());
    }
    Ok(min..=max)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn prepare(
    state: &DspState,
    request: &mut ClusterWindowRequest,
    range: Option<RangeInclusive<u64>>,
) -> Result<ClusterRotation, String> {
    check_source(state, request)?;
    if request
        .channels
        .iter()
        .any(|ch| state.scanner.is_locked_out(&ch.key))
    {
        return Err("Cluster snapshot contains a locked-out bookmark".into());
    }
    let centers = match range {
        Some(range) => legal_centers(state.converter_offset_hz, range)?,
        None => request.center_hz..=request.center_hz,
    };
    let rate = state.frontend.effective_sample_rate();
    let limits = ClusterLimits {
        capture_rate_hz: state.sample_rate.floor() as u32,
        edge_guard_hz: request.edge_guard_hz,
        vfo_span_hz: rate.floor() as u32,
        min_center_hz: *centers.start(),
        max_center_hz: *centers.end(),
    };
    let rotation = ClusterRotation::new(
        std::mem::take(&mut request.channels),
        limits,
        request.center_hz,
        rate,
        profile(state, request.priority_interruption),
    )
    .map_err(|e| e.to_string())?;
    if request.speech.is_some() && rotation.max_audio_frames() > ClusterSpeech::MAX_FRAMES {
        return Err("Cluster interval exceeds speech packet capacity".into());
    }
    Ok(rotation)
}

fn confirm_stream(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    center: f64,
) -> Result<Continuity, String> {
    let source = state.source.as_mut().ok_or("Receiver unavailable")?;
    let rtl = state.source_type == SourceType::RtlSdr;
    let previous = source.read_segment();
    let result = if rtl {
        source.tune_fresh(center)
    } else {
        source.tune_now(center)
    };
    // Even a rolled-back tune can have restarted the hardware stream.
    state.frontend.reset_stream();
    if let Err(e) = result {
        if matches!(
            e,
            SourceError::TuneRestoreFailed { .. }
                | SourceError::NotRunning
                | SourceError::ReadFailed(_)
        ) {
            stop_source(state, tx);
        }
        return Err(e.to_string());
    }
    let marker = if rtl {
        source
            .read_segment()
            .filter(|id| Some(*id) != previous)
            .map(Continuity::Rtl)
            .ok_or("RTL-SDR did not start a fresh IQ stream")
    } else {
        source
            .iq_loss()
            .map(|loss| Continuity::Airspy(loss.read))
            .ok_or("No IQ continuity marker")
    };
    let marker = marker.inspect_err(|_| {
        // A successful write to a different center invalidates the previous
        // tune. Without a fresh boundary neither center is safe to play.
        if center.to_bits() != state.center_freq.to_bits() {
            stop_source(state, tx);
        }
    })?;
    state.center_freq = center;
    Ok(marker)
}

/// The shared FFT buffer has no per-frame RF metadata. Until the display
/// follows visits, publish only frames captured on its manual axis.
pub(super) fn on_manual_center(state: &DspState) -> bool {
    state
        .cluster
        .as_ref()
        .is_none_or(|s| s.home.to_bits() == state.center_freq.to_bits())
}

#[allow(
    clippy::cast_precision_loss,
    reason = "centers bounded to exact f64 integers"
)]
fn enter(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    rotation: &ClusterRotation,
) -> Result<(Continuity, ClusterEvent), String> {
    let (index, total, center_hz) = rotation.visit();
    let marker = confirm_stream(state, tx, center_hz as f64)?;
    Ok((
        marker,
        ClusterEvent::Window {
            index,
            total,
            center_hz,
        },
    ))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn settle_samples(rate: f64) -> usize {
    (rate * f64::from(sdr_scanner::SETTLE_MS) / 1000.0).ceil() as usize
}

pub(super) fn start(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    mut request: ClusterWindowRequest,
    range: Option<RangeInclusive<u64>>,
) {
    let announce = range.is_some();
    let home = state.center_freq;
    let prepared = prepare(state, &mut request, range).and_then(|rotation| {
        enter(state, tx, &rotation).map(|(marker, visit)| (rotation, marker, visit))
    });
    let (rotation, continuity, visit) = match prepared {
        Ok(info) => info,
        Err(error) => {
            let reason = restore(state, tx, home).err().unwrap_or(error);
            let _ = request.events.send(ClusterEvent::Rejected(reason));
            return;
        }
    };
    let rate = state.frontend.effective_sample_rate();
    let started = ClusterEvent::Started {
        effective_rate_hz: rate,
        dwell_only: !state.radio.if_chain().squelch_active(),
    };
    if request.events.send(started).is_err() || (announce && request.events.send(visit).is_err()) {
        let _ = restore(state, tx, home);
        reset_manual_path(state);
        return;
    }
    state.cluster = Some(Box::new(Session {
        rotation,
        home,
        base: 0,
        owner: None,
        events: request.events,
        speech: request.speech,
        end: 0,
        settle: settle_samples(rate),
        continuity,
    }));
}

// An outgoing source or a confirmed satellite takeover has no use for
// another hardware write. Retain the manual center for the next Play.
pub(super) fn retire(state: &mut DspState) {
    abandon(state, ClusterEvent::Stopped);
}

fn abandon(state: &mut DspState, event: ClusterEvent) {
    if let Some(session) = state.cluster.take() {
        state.center_freq = session.home;
        session.finish(event);
        reset_manual_path(state);
    }
}

fn restore(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, home: f64) -> Result<(), String> {
    if state.center_freq.to_bits() == home.to_bits() {
        return Ok(());
    }
    if !state.running {
        state.center_freq = home;
        return Ok(());
    }
    let result = confirm_stream(state, tx, home);
    state.center_freq = home;
    if let Err(error) = result {
        let message = format!("Cluster scan could not restore the manual tune: {error}");
        let _ = tx.send(DspToUi::Error(message.clone()));
        if state.running {
            stop_source(state, tx);
        }
        return Err(message);
    }
    Ok(())
}

pub(super) fn stop(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) -> Result<(), String> {
    finish(state, tx, ClusterEvent::Stopped)
}

const IQ_GAP: &str = "Cluster scan interrupted by a gap in the IQ stream";

pub(super) fn interrupted(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    error: &SourceError,
) -> Result<(), SourceError> {
    let event = ClusterEvent::Failed(IQ_GAP.into());
    if matches!(
        error,
        SourceError::ReadFailed(_) | SourceError::TuneRestoreFailed { .. }
    ) {
        abandon(state, event);
        return Ok(());
    }
    finish(state, tx, event).map_err(SourceError::ReadFailed)
}

pub(super) fn frontend_failed(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    error: &sdr_types::DspError,
) {
    if state.cluster.is_some() {
        let _ = finish(
            state,
            tx,
            ClusterEvent::Failed(format!("IQ frontend failed: {error}")),
        );
    }
}

fn finish(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    event: ClusterEvent,
) -> Result<(), String> {
    if let Some(session) = state.cluster.take() {
        let result = restore(state, tx, session.home);
        session.finish(match &result {
            Ok(()) => event,
            Err(message) => ClusterEvent::Failed(message.clone()),
        });
        reset_manual_path(state);
        return result;
    }
    Ok(())
}

fn reset_manual_path(state: &mut DspState) {
    state.frontend.reset_stream();
    state.audio_buf.clear();
    if let Some(vfo) = &mut state.vfo {
        vfo.reset();
    }
    state.radio.af_chain_mut().reset_squelch_history();
    source::on_tune_change(state);
}

// Other geometry, gate, snapshot and source commands invalidate this
// exact window. Never carry it across manual tuning or a quick restart.
pub(super) fn before_command(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, cmd: &UiToDsp) {
    if state.cluster.is_none() {
        return;
    }
    match cmd {
        UiToDsp::SetVolume(_)
        | UiToDsp::SetFftEnabled(_)
        | UiToDsp::SetFftRate(_)
        | UiToDsp::SetFftSize(_)
        | UiToDsp::SetWindowFunction(_)
        | UiToDsp::SetAudioDevice(_)
        | UiToDsp::SetAudioSinkType(_)
        | UiToDsp::SetNetworkSinkConfig { .. }
        | UiToDsp::RefreshAirspyDevices
        | UiToDsp::StartClusterWindow(_)
        | UiToDsp::StartClusterScan { .. }
        | UiToDsp::Stop
        | UiToDsp::Shutdown(_)
        // The recording handlers transfer ownership only after the file opens.
        | UiToDsp::StartAudioRecording(_)
        | UiToDsp::StartSatelliteAudioRecording(_)
        | UiToDsp::StartIqRecording(_)
        | UiToDsp::StopAudioRecording
        | UiToDsp::StopIqRecording
        | UiToDsp::DisableTranscription
        | UiToDsp::DisableAudioTap
        | UiToDsp::TryWefaxTune { .. }
        | UiToDsp::SetOrbcommEnabled(_)
        | UiToDsp::SetAcarsEnabled(_)
        | UiToDsp::TrySatelliteTune(_) => {}
        _ => { let _ = stop(state, tx); }
    }
}

impl Session {
    fn finish(self, event: ClusterEvent) {
        if self.owner.is_some() {
            let _ = self.events.send(ClusterEvent::Owner(None));
        }
        let _ = self.events.send(event);
    }

    fn push(
        &mut self,
        state: &mut DspState,
        tx: &mpsc::Sender<DspToUi>,
        count: usize,
    ) -> Result<(), String> {
        let skip = count.min(self.settle);
        self.settle -= skip;
        let input = &state.processed_buf[skip..count];
        let mut status = Ok(());
        state.audio_buf.clear();
        let advance = self
            .rotation
            .push(input, |mut block| {
                if status.is_err() {
                    return;
                }
                if self.owner != block.selection.owner {
                    self.owner = block.selection.owner;
                    if self.events.send(ClusterEvent::Owner(self.owner)).is_err() {
                        status = Err("Cluster subscriber disconnected");
                        return;
                    }
                }
                block.end_sample += self.base;
                status = send_speech(&mut self.speech, self.end, &block);
                self.end = block.end_sample;
                state.audio_buf.extend_from_slice(block.audio);
            })
            .map_err(|e| e.to_string())?;
        status?;
        if !state.audio_buf.is_empty() {
            audio::play(state, tx, state.audio_buf.len());
        }
        if advance {
            let (marker, visit) = enter(state, tx, &self.rotation)?;
            self.continuity = marker;
            self.settle = settle_samples(state.frontend.effective_sample_rate());
            self.base = self.end;
            self.events
                .send(visit)
                .map_err(|_| "Cluster subscriber disconnected")?;
        }
        Ok(())
    }
}

fn send_speech(
    speech: &mut Option<mpsc::SyncSender<ClusterSpeech>>,
    start: u64,
    block: &ClusterBlock<'_>,
) -> Result<(), &'static str> {
    if let (Some(channel_index), Some(output)) = (block.audible, speech.as_ref()) {
        let mut audio = arrayvec::ArrayVec::new();
        audio
            .try_extend_from_slice(block.audio)
            .map_err(|_| "Cluster speech packet overflow")?;
        let packet = ClusterSpeech {
            channel_index,
            samples: start..block.end_sample,
            audio,
        };
        if let Err(mpsc::TrySendError::Disconnected(_)) = output.try_send(packet) {
            *speech = None;
        }
    }
    Ok(())
}

pub(super) fn process(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    count: usize,
    loss: Option<IqLoss>,
) {
    let Some(mut session) = state.cluster.take() else {
        return;
    };
    let continuous = match session.continuity {
        Continuity::Airspy(previous) => loss == Some(previous),
        Continuity::Rtl(segment) => {
            state.source.as_ref().and_then(|s| s.read_segment()) == Some(segment)
        }
    };
    let result = if continuous {
        session.push(state, tx, count)
    } else {
        Err(IQ_GAP.into())
    };
    state.cluster = Some(session);
    if let Err(error) = result {
        let _ = finish(state, tx, ClusterEvent::Failed(error));
    }
}
