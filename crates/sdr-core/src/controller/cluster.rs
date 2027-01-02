//! One confirmed local receiver window at a time. The manual VFO and radio
//! settings remain parked while the cluster receiver owns the audio path.

use super::scanner::log::{SWITCHED_OFF, StopReason};
use super::{DspState, DspToUi, SourceType, UiToDsp, audio, bias, mpsc, source, stop_source};
use crate::messages::{ClusterEvent, ClusterSpeech, ClusterWindowRequest, IqLoss};
use sdr_scanner::cluster::{ClusterBlock, ClusterRotation};
use sdr_types::SourceError;
use std::ops::RangeInclusive;

mod bookmarks;
mod continuity;
mod even_span;
mod full_rate;
mod log;
mod plan;
mod range;
mod visits;
use bookmarks::Subscriber;
pub(super) use bookmarks::start_bookmarks;
pub(super) use continuity::accept_read;
use continuity::{Continuity, confirm_stream};
use full_rate::Parked;
use log::Log;
pub(super) use log::{ENABLED, Restart};
use plan::{check_source, prepare};
pub(super) use range::{inspect_range, range_command, range_lost, ready_to_read, start_range};
use visits::Bookmarks;

pub(super) struct Session {
    scan: Scan,
    home: f64,
    parked: Parked,
    settle: usize,
    continuity: Continuity,
}

enum Scan {
    Bookmarks(Box<Bookmarks>),
    Range(Box<range::Search>),
}

/// Only the panel subscriber has a display that follows the visited windows.
pub(super) fn panel_center(state: &DspState) -> Option<u64> {
    let session = state.scan.cluster.as_ref()?;
    match &session.scan {
        Scan::Bookmarks(b) => b.events.is_panel().then(|| b.rotation.visit().2),
        Scan::Range(search) => Some(search.center()),
    }
}

/// Consumers without a cluster axis stay on the parked manual center.
pub(super) fn on_manual_center(state: &DspState) -> bool {
    state
        .scan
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
    let marker = confirm_stream(state, tx, center_hz as f64, false).map_err(|e| e.to_string())?;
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
        .map_err(|e| (e.name(), e.to_string()))
        .and_then(|()| {
            plan::prepare_engine(state, &request, range).map_err(|e| (log::PLAN_REJECTED, e))
        });
    let rotation = match planned {
        Ok(rotation) => rotation,
        Err((reason, error)) => {
            log::not_started(state, reason);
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
        ENABLED,
    );
}

fn begin(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    rotation: ClusterRotation,
    events: Subscriber,
    speech: Option<mpsc::SyncSender<ClusterSpeech>>,
    announce: bool,
    reason: StopReason,
) {
    let home = state.center_freq;
    let mut log = Log::new(state);
    let entered = enter(state, tx, &rotation)
        .and_then(|info| full_rate::take(state, tx).map(|parked| (info, parked)));
    let ((continuity, visit), parked) = match entered {
        Ok(entered) => entered,
        Err(error) => {
            log.hop_failed(state, &rotation);
            let reason = restore(state, tx, home).err().unwrap_or(error);
            let _ = events.end(ClusterEvent::Rejected(reason), bias::lost_told(state));
            return;
        }
    };
    if events.is_panel() {
        handoff(state, tx);
    }
    let rate = state.frontend.effective_sample_rate();
    let started = ClusterEvent::Started {
        effective_rate_hz: rate,
        dwell_only: !state.radio.any_squelch_preference(),
    };
    if events.send(started).is_err() || (announce && events.send(visit).is_err()) {
        log.client_gone_at_start(state);
        full_rate::give_back(state, tx, parked);
        let _ = restore(state, tx, home);
        reset_manual_path(state);
        return;
    }
    log.started(state, &rotation, events.is_panel(), reason);
    state.bufs.audio.clear();
    let frames = rotation.max_frames_per_read(state.bufs.iq.len());
    state.bufs.audio.reserve(frames);
    state.scan.cluster = Some(Session {
        scan: Scan::Bookmarks(Box::new(Bookmarks::new(rotation, events, speech, log))),
        home,
        parked,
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
pub(super) fn retire(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, reason: StopReason) {
    abandon(state, tx, ClusterEvent::Stopped, reason);
}

fn abandon(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    event: ClusterEvent,
    reason: StopReason,
) {
    if let Some(mut session) = state.scan.cluster.take() {
        session.log_stop(state, reason);
        full_rate::give_back(state, tx, session.parked);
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
        let message = format!(
            "Cluster scan could not restore the manual tune: {}",
            error.cause()
        );
        if !bias::lost_told(state) {
            let _ = tx.send(DspToUi::Error(message.clone()));
        }
        if state.running {
            stop_source(state, tx, source::Ended::ChangeFailed);
        }
        return Err(message);
    }
    Ok(())
}

pub(super) fn stop(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    reason: StopReason,
) -> Result<(), String> {
    finish(state, tx, ClusterEvent::Stopped, reason)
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
        SourceError::ReadFailed(_)
            | SourceError::Disconnected { .. }
            | SourceError::TuneRestoreFailed { .. }
    ) {
        bias::report_if_lost(state, tx, error);
        abandon(state, tx, event, log::LIVE_TUNE_FAILED);
        return Ok(());
    }
    // A failed restore has a text of its own, so the reply keeps the cause
    // of the refused tune.
    finish(state, tx, event, log::LIVE_TUNE_FAILED).map_err(|_| {
        let cause = error.cause();
        if bias::lost_told(state) {
            SourceError::Disconnected { cause }
        } else {
            SourceError::ReadFailed(cause)
        }
    })
}

pub(super) fn frontend_failed(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    error: &sdr_types::DspError,
) {
    if state.scan.cluster.is_some() {
        let _ = finish(
            state,
            tx,
            ClusterEvent::Failed(format!("IQ frontend failed: {error}")),
            log::FRONTEND_FAILED,
        );
    }
}

fn finish(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    event: ClusterEvent,
    reason: StopReason,
) -> Result<(), String> {
    if let Some(mut session) = state.scan.cluster.take() {
        session.log_stop(state, reason);
        full_rate::give_back(state, tx, session.parked);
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
    state.bufs.audio.clear();
    if let Some(vfo) = &mut state.channel.vfo {
        vfo.reset();
    }
    state.radio.af_chain_mut().reset_squelch_history();
    source::on_tune_change(state);
}

pub(super) fn range_active(state: &DspState) -> bool {
    matches!(
        state.scan.cluster.as_ref().map(|s| &s.scan),
        Some(Scan::Range(_))
    )
}

pub(super) fn manual_tune(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    freq: f64,
) -> Result<(), String> {
    // Keep cleanup during a fatal write from announcing a successful stop.
    let session = state.scan.cluster.take();
    let result = confirm_stream(state, tx, freq, true);
    state.scan.cluster = session;
    match result {
        Ok(_) => {
            retire(state, tx, log::TUNED);
            source::commit_center_tune(state, freq);
            Ok(())
        }
        Err(error) => {
            // A failed restore of the parked tune has a text of its own.
            let _ = finish(
                state,
                tx,
                ClusterEvent::Failed(error.to_string()),
                log::TUNED,
            );
            Err(error.cause())
        }
    }
}

// Other geometry, gate, snapshot and source commands invalidate this
// exact window. Never carry it across manual tuning or a quick restart.
// Returns how and why to start the scan again after the command.
pub(super) fn before_command(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    cmd: &UiToDsp,
) -> Option<(bool, StopReason)> {
    let session = state.scan.cluster.as_mut()?;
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
                let reason = log::ended_by(cmd, true);
                if stop(state, tx, reason).is_err() {
                    log::not_started(state, log::RESTORE_FAILED);
                    return None;
                }
                return Some((priority, reason));
            }
            b.events.is_panel()
        }
    };
    if panel && matches!(cmd, UiToDsp::EnableTranscription(_)) {
        return None;
    }
    if !preserves_scan(cmd) {
        let _ = stop(state, tx, log::ended_by(cmd, false));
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
    /// Call before the receiver is tuned back, which takes time.
    fn log_stop(&mut self, state: &mut DspState, reason: StopReason) {
        match &mut self.scan {
            Scan::Bookmarks(b) => b.log_stop(state, reason),
            Scan::Range(search) => search.log_stop(state, reason),
        }
    }

    fn finish(self, state: &mut DspState, event: ClusterEvent) {
        // The panel says that the scan has ended. The reason is in the
        // message for the lost connection, and not here again.
        let lost = bias::lost_told(state);
        match self.scan {
            Scan::Bookmarks(b) => {
                b.events.route_owner(state, None);
                if b.owner.is_some() {
                    let _ = b.events.send(ClusterEvent::Owner(None));
                }
                let _ = b.events.end(event, lost);
            }
            Scan::Range(search) if lost => {
                search.finish(state, ClusterEvent::Failed(range::RECEIVER_LOST.into()));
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
        state.bufs.audio.clear();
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

pub(super) fn process(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, count: usize) {
    let Some(mut session) = state.scan.cluster.take() else {
        return;
    };
    let processed = std::mem::take(&mut state.bufs.processed);
    let result = session.push(state, tx, &processed[..count]);
    state.bufs.processed = processed;
    state.scan.cluster = Some(session);
    if let Err(error) = result {
        let _ = finish(state, tx, ClusterEvent::Failed(error), log::RECEIVE_FAILED);
    }
}
