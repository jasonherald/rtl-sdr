//! One confirmed local receiver window at a time. The manual VFO and radio
//! settings remain parked while the cluster receiver owns the audio path.

use super::{DspState, DspToUi, SourceType, UiToDsp, audio, mpsc, source, stop_source};
use crate::messages::{ClusterEvent, ClusterSpeech, ClusterWindowRequest, IqLoss};
use sdr_scanner::cluster::{ClusterBlock, ClusterRotation};
use sdr_types::SourceError;
use std::ops::RangeInclusive;

mod bookmarks;
mod plan;
mod range;
use bookmarks::Subscriber;
pub(super) use bookmarks::start_bookmarks;
use plan::{check_source, prepare};
pub(super) use range::{inspect_range, range_command, range_lost, ready_to_read, start_range};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Continuity {
    Airspy(IqLoss),
    Rtl(u64),
}

pub(super) struct Session {
    scan: Scan,
    home: f64,
    settle: usize,
    continuity: Continuity,
}

enum Scan {
    Bookmarks(Box<Bookmarks>),
    Range(Box<range::Search>),
}

struct Bookmarks {
    rotation: ClusterRotation,
    base: u64,
    events: Subscriber,
    speech: Option<mpsc::SyncSender<ClusterSpeech>>,
    owner: Option<usize>,
    end: u64,
}

fn confirm_stream(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    center: f64,
    fresh: bool,
) -> Result<Continuity, String> {
    let source = state.source.as_mut().ok_or("Receiver unavailable")?;
    let rtl = state.source_type == SourceType::RtlSdr;
    let previous = source.read_segment();
    let result = if rtl || fresh {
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

/// Only the panel subscriber has a display that follows the visited windows.
pub(super) fn panel_center(state: &DspState) -> Option<u64> {
    let session = state.cluster.as_ref()?;
    match &session.scan {
        Scan::Bookmarks(b) => b.events.is_panel().then(|| b.rotation.visit().2),
        Scan::Range(search) => Some(search.center()),
    }
}

/// Consumers without a cluster axis stay on the parked manual center.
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
    let marker = confirm_stream(state, tx, center_hz as f64, false)?;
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
    request: ClusterWindowRequest,
    range: Option<RangeInclusive<u64>>,
) {
    let announce = range.is_some();
    let planned = plan::check_engine(state, &request)
        .map_err(|e| e.to_string())
        .and_then(|()| {
            let rotation = prepare(
                state,
                request.channels,
                request.center_hz,
                request.edge_guard_hz,
                request.priority_interruption,
                range,
            )?;
            if request.speech.is_some() && rotation.max_audio_frames() > ClusterSpeech::MAX_FRAMES {
                return Err("Cluster interval exceeds speech packet capacity".into());
            }
            Ok(rotation)
        });
    let rotation = match planned {
        Ok(rotation) => rotation,
        Err(error) => {
            let _ = request.events.send(ClusterEvent::Rejected(error));
            return;
        }
    };
    begin(
        state,
        tx,
        rotation,
        Subscriber::Engine(request.events),
        request.speech,
        announce,
    );
}

fn begin(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    rotation: ClusterRotation,
    events: Subscriber,
    speech: Option<mpsc::SyncSender<ClusterSpeech>>,
    announce: bool,
) {
    let home = state.center_freq;
    let (continuity, visit) = match enter(state, tx, &rotation) {
        Ok(info) => info,
        Err(error) => {
            let reason = restore(state, tx, home).err().unwrap_or(error);
            let _ = events.send(ClusterEvent::Rejected(reason));
            return;
        }
    };
    if events.is_panel() {
        handoff(state, tx);
    }
    let rate = state.frontend.effective_sample_rate();
    let started = ClusterEvent::Started {
        effective_rate_hz: rate,
        dwell_only: !state.radio.if_chain().squelch_active(),
    };
    if events.send(started).is_err() || (announce && events.send(visit).is_err()) {
        let _ = restore(state, tx, home);
        reset_manual_path(state);
        return;
    }
    state.audio_buf.clear();
    state
        .audio_buf
        .reserve(rotation.max_frames_per_read(state.iq_buf.len()));
    state.cluster = Some(Session {
        scan: Scan::Bookmarks(Box::new(Bookmarks {
            rotation,
            base: 0,
            owner: None,
            events,
            speech,
            end: 0,
        })),
        home,
        settle: settle_samples(rate),
        continuity,
    });
}

// Only a confirmed takeover may interrupt the manual writer or transcript.
fn handoff(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) {
    super::scanner::handoff_recording(state, tx);
    super::transcription::park_manual(state);
}

// An outgoing source or a confirmed satellite takeover has no use for
// another hardware write. Retain the manual center for the next Play.
pub(super) fn retire(state: &mut DspState) {
    abandon(state, ClusterEvent::Stopped);
}

fn abandon(state: &mut DspState, event: ClusterEvent) {
    if let Some(session) = state.cluster.take() {
        state.center_freq = session.home;
        session.finish(state, event);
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
    let result = confirm_stream(state, tx, home, false);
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
        session.finish(
            state,
            match &result {
                Ok(()) => event,
                Err(message) => ClusterEvent::Failed(message.clone()),
            },
        );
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

pub(super) fn range_active(state: &DspState) -> bool {
    matches!(
        state.cluster.as_ref().map(|s| &s.scan),
        Some(Scan::Range(_))
    )
}

pub(super) fn manual_tune(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    freq: f64,
) -> Result<(), String> {
    // Keep cleanup during a fatal write from announcing a successful stop.
    let session = state.cluster.take();
    let result = confirm_stream(state, tx, freq, true);
    state.cluster = session;
    match result {
        Ok(_) => {
            retire(state);
            source::commit_center_tune(state, freq);
            Ok(())
        }
        Err(error) => {
            finish(state, tx, ClusterEvent::Failed(error.clone()))?;
            Err(error)
        }
    }
}

// Other geometry, gate, snapshot and source commands invalidate this
// exact window. Never carry it across manual tuning or a quick restart.
pub(super) fn before_command(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    cmd: &UiToDsp,
) -> Option<bool> {
    let session = state.cluster.as_mut()?;
    let panel = match &mut session.scan {
        // Bookmark edits never change the range snapshot. An explicit
        // manual tune transfers ownership directly after acknowledgement.
        Scan::Range(_)
            if matches!(
                cmd,
                UiToDsp::Tune { .. }
                    | UiToDsp::SetScannerEnabled(true)
                    | UiToDsp::UpdateScannerChannels(_)
                    | UiToDsp::LockoutScannerChannel(_)
                    | UiToDsp::UnlockScannerChannel(_)
            ) =>
        {
            return None;
        }
        Scan::Range(_) => true,
        Scan::Bookmarks(b) => {
            if let Some(priority) = b.events.prepare_edit(cmd) {
                return stop(state, tx).ok().map(|()| priority);
            }
            b.events.is_panel()
        }
    };
    if panel && matches!(cmd, UiToDsp::EnableTranscription(_)) {
        return None;
    }
    if !preserves_scan(cmd) {
        let _ = stop(state, tx);
    }
    None
}

fn preserves_scan(cmd: &UiToDsp) -> bool {
    matches!(
        cmd,
        UiToDsp::SetVolume(_)
        | UiToDsp::SetFftEnabled(_)
        | UiToDsp::SetFftRate(_)
        | UiToDsp::SetFftSize(_)
        | UiToDsp::SetWindowFunction(_)
        | UiToDsp::SetAudioDevice(_)
        | UiToDsp::SetAudioSinkType(_)
        | UiToDsp::SetNetworkSinkConfig { .. }
        | UiToDsp::RefreshAirspyDevices
        | UiToDsp::InspectRange(_)
        | UiToDsp::StartRangeSearch(_)
        | UiToDsp::RangeSearch(_)
        | UiToDsp::StartBookmarkCluster { .. }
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
        | UiToDsp::TrySatelliteTune(_)
    )
}

impl Session {
    fn finish(self, state: &mut DspState, event: ClusterEvent) {
        match self.scan {
            Scan::Bookmarks(b) => {
                b.events.route_owner(state, None);
                if b.owner.is_some() {
                    let _ = b.events.send(ClusterEvent::Owner(None));
                }
                let _ = b.events.send(event);
            }
            Scan::Range(search) => search.finish(state, event),
        }
    }

    fn push(
        &mut self,
        state: &mut DspState,
        tx: &mpsc::Sender<DspToUi>,
        processed: &[sdr_types::Complex],
    ) -> Result<(), String> {
        let count = processed.len();
        let skip = count.min(self.settle);
        self.settle -= skip;
        let input = &processed[skip..];
        state.audio_buf.clear();
        if self.settle > 0 {
            return Ok(());
        }
        let next = match &mut self.scan {
            Scan::Bookmarks(b) => b.push(state, tx, input)?,
            Scan::Range(search) => search.push(state, tx, input)?,
        };
        if let Some(marker) = next {
            self.continuity = marker;
            self.settle = settle_samples(state.frontend.effective_sample_rate());
        }
        Ok(())
    }
}

impl Bookmarks {
    fn push(
        &mut self,
        state: &mut DspState,
        tx: &mpsc::Sender<DspToUi>,
        input: &[sdr_types::Complex],
    ) -> Result<Option<Continuity>, String> {
        let mut status = Ok(());
        let advance = self
            .rotation
            .push(input, |mut block| {
                if status.is_err() {
                    return;
                }
                if self.owner != block.selection.owner {
                    self.owner = block.selection.owner;
                    self.events.route_owner(state, self.owner);
                    if self.events.send(ClusterEvent::Owner(self.owner)).is_err() {
                        status = Err("Cluster subscriber disconnected");
                        return;
                    }
                }
                self.events.route_transcript(state, &block);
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
            self.base = self.end;
            self.events
                .send(visit)
                .map_err(|()| "Cluster subscriber disconnected")?;
            return Ok(Some(marker));
        }
        Ok(None)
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

/// Reject discontinuous input before either FFT publication or demodulation.
pub(super) fn accept_read(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    loss: Option<IqLoss>,
) -> bool {
    let Some(session) = &state.cluster else {
        return true;
    };
    let continuous = match session.continuity {
        Continuity::Airspy(previous) => loss == Some(previous),
        Continuity::Rtl(segment) => {
            state.source.as_ref().and_then(|s| s.read_segment()) == Some(segment)
        }
    };
    if !continuous {
        let _ = finish(state, tx, ClusterEvent::Failed(IQ_GAP.into()));
    }
    continuous
}

pub(super) fn process(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, count: usize) {
    let Some(mut session) = state.cluster.take() else {
        return;
    };
    let processed = std::mem::take(&mut state.processed_buf);
    let result = session.push(state, tx, &processed[..count]);
    state.processed_buf = processed;
    state.cluster = Some(session);
    if let Err(error) = result {
        let _ = finish(state, tx, ClusterEvent::Failed(error));
    }
}
