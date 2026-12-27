//! Single-window DSP routing for an explicitly requested, already tuned
//! local receiver. Do not send a sequential hop event for an offset change.

use super::{DspState, DspToUi, SourceType, UiToDsp, audio, mpsc, source, stop_source};
use crate::messages::{ClusterEvent, ClusterSpeech, ClusterWindowRequest, IqLoss};
use sdr_scanner::cluster::{
    ClusterBlock, ClusterConfig, ClusterLimits, ClusterReceiver, ClusterSquelch, plan_clusters,
};
use sdr_types::SourceError;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Continuity {
    Airspy(IqLoss),
    Rtl(u64),
}

pub(super) struct Session {
    receiver: ClusterReceiver,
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

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn prepare(state: &DspState, request: &ClusterWindowRequest) -> Result<ClusterReceiver, String> {
    check_source(state, request)?;
    // Reject the stale snapshot as a unit so event indices remain stable.
    if request
        .channels
        .iter()
        .any(|ch| state.scanner.is_locked_out(&ch.key))
    {
        return Err("Cluster snapshot contains a locked-out bookmark".into());
    }
    let rate = state.frontend.effective_sample_rate();
    let limits = ClusterLimits {
        capture_rate_hz: state.sample_rate.floor() as u32,
        edge_guard_hz: request.edge_guard_hz,
        vfo_span_hz: rate.floor() as u32,
        min_center_hz: request.center_hz,
        max_center_hz: request.center_hz,
    };
    let windows = plan_clusters(&request.channels, limits).map_err(|e| e.to_string())?;
    let [window] = windows.as_slice() else {
        return Err("Expected one nonempty window at the current center".into());
    };
    let receiver = ClusterReceiver::new(
        &request.channels,
        window,
        request.center_hz,
        rate,
        profile(state, request.priority_interruption),
    )
    .map_err(|e| e.to_string())?;
    if request.speech.is_some() && receiver.max_audio_frames() > ClusterSpeech::MAX_FRAMES {
        return Err("Cluster interval exceeds speech packet capacity".into());
    }
    Ok(receiver)
}

/// Confirm the live stream only after all fallible path setup.
fn confirm_stream(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) -> Result<Continuity, String> {
    let source = state.source.as_mut().ok_or("Receiver unavailable")?;
    let rtl = state.source_type == SourceType::RtlSdr;
    let previous = source.read_segment();
    let result = if rtl {
        source.tune_fresh(state.center_freq)
    } else {
        source.tune_now(state.center_freq)
    };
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
    if rtl {
        let segment = source
            .read_segment()
            .filter(|id| Some(*id) != previous)
            .ok_or("RTL-SDR did not start a fresh IQ stream")?;
        // The new USB stream must not inherit pre-tune IQ correction or
        // decimation history. Keep the user's display and RF settings.
        source::rebuild_frontend(state)?;
        Ok(Continuity::Rtl(segment))
    } else {
        source
            .iq_loss()
            .map(|loss| Continuity::Airspy(loss.read))
            .ok_or_else(|| "No IQ continuity marker".into())
    }
}

pub(super) fn start(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    request: ClusterWindowRequest,
) {
    let prepared = prepare(state, &request)
        .and_then(|receiver| confirm_stream(state, tx).map(|marker| (receiver, marker)));
    let (receiver, continuity) = match prepared {
        Ok(pair) => pair,
        Err(error) => {
            let _ = request.events.send(ClusterEvent::Rejected(error));
            return;
        }
    };
    let rate = state.frontend.effective_sample_rate();
    let started = ClusterEvent::Started {
        effective_rate_hz: rate,
        dwell_only: !state.radio.if_chain().squelch_active(),
    };
    if request.events.send(started).is_err() {
        return;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let settle = (rate * f64::from(sdr_scanner::SETTLE_MS) / 1000.0).ceil() as usize;
    state.cluster = Some(Box::new(Session {
        receiver,
        owner: None,
        events: request.events,
        speech: request.speech,
        end: 0,
        settle,
        continuity,
    }));
}

pub(super) fn stop(state: &mut DspState) {
    finish(state, ClusterEvent::Stopped);
}

const IQ_GAP: &str = "Cluster scan interrupted by a gap in the IQ stream";

pub(super) fn interrupted(state: &mut DspState) {
    finish(state, ClusterEvent::Failed(IQ_GAP.into()));
}

pub(super) fn frontend_failed(state: &mut DspState, error: &sdr_types::DspError) {
    if state.cluster.is_some() {
        finish(
            state,
            ClusterEvent::Failed(format!("IQ frontend failed: {error}")),
        );
    }
}

fn finish(state: &mut DspState, event: ClusterEvent) {
    if let Some(session) = state.cluster.take() {
        session.finish(event);
        reset_manual_path(state);
    }
}

fn reset_manual_path(state: &mut DspState) {
    state.audio_buf.clear();
    if let Some(vfo) = &mut state.vfo {
        vfo.reset();
    }
    state.radio.af_chain_mut().reset_squelch_history();
    source::on_tune_change(state);
}

// Other geometry, gate, snapshot and source commands invalidate this
// exact window. Never carry it across manual tuning or a quick restart.
pub(super) fn before_command(state: &mut DspState, cmd: &UiToDsp) {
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
        _ => stop(state),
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
        self.receiver
            .push(input, |block| {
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
                status = send_speech(&mut self.speech, self.end, &block);
                self.end = block.end_sample;
                state.audio_buf.extend_from_slice(block.audio);
            })
            .map_err(|e| e.to_string())?;
        status?;
        if !state.audio_buf.is_empty() {
            audio::play(state, tx, state.audio_buf.len());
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
    match result {
        Ok(()) => state.cluster = Some(session),
        Err(error) => {
            session.finish(ClusterEvent::Failed(error));
            reset_manual_path(state);
        }
    }
}
