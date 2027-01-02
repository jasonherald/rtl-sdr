//! Receiver side of Range Search. Plan only against confirmed DSP state.
//! The source applies converter correction exactly once, at tune time.
use super::super::transcription;
use super::log::{CLIENT_GONE, PLAN_REJECTED, RECEIVE_FAILED};
use super::{
    ClusterEvent, Continuity, DspState, DspToUi, SWITCHED_OFF, Scan, Session, SourceType,
    StopReason, audio, bias, full_rate, mpsc, plan,
};
use crate::controller::scanner::log::SOURCE_STOPPED;
use crate::messages::{RangeEventKind as Event, RangePreflightError as Preflight, RangeReceiver};
use sdr_scanner::{
    ChangeReason,
    cluster::{ClusterConfig, ClusterReceiver},
    range::{
        FrequencyGrid,
        sweep::{Command, Phase, RangeSweep, Visit},
        windows::{RangePlan, ReceiverGeometry, SearchWindow},
    },
};

mod log;
mod routing;
mod start;
use log::SearchLog;
use routing::Output;
use start::Refusal;
pub(in crate::controller) use start::start_range;

pub(super) struct Search {
    grid: FrequencyGrid,
    geometry: ReceiverGeometry,
    config: ClusterConfig,
    identify_ctcss: bool,
    plan: RangePlan,
    sweep: RangeSweep,
    settling: Option<ClusterReceiver>,
    output: Output,
    log: SearchLog,
}

type Tx = mpsc::Sender<DspToUi>;

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn geometry(state: &DspState) -> Result<ReceiverGeometry, Preflight> {
    let rate = state.sample_rate;
    let source = state.source.as_ref().ok_or(Preflight::Unavailable)?;
    if !state.running
        || !(1.0..=f64::from(u32::MAX)).contains(&rate)
        || rate.fract() != 0.0
        || rate.to_bits() != source.sample_rate().to_bits()
        || rate.to_bits() != state.frontend.sample_rate().to_bits()
    {
        return Err(Preflight::Rate);
    }
    match state.source_type {
        SourceType::Airspy if source.iq_loss().is_some() => (),
        SourceType::RtlSdr if state.rtl.direct_sampling_mode != 0 => {
            return Err(Preflight::DirectSampling);
        }
        SourceType::RtlSdr if source.read_segment().is_some() => (),
        _ => return Err(Preflight::Unverified),
    }
    let bands = source.tuner_bands();
    let (Some(first), Some(last)) = (bands.first(), bands.last()) else {
        return Err(Preflight::Limits);
    };
    Ok(ReceiverGeometry {
        source_id: state.source_id.0,
        min_tuner_hz: *first.start(),
        max_tuner_hz: *last.end(),
        converter_offset_hz: state.converter_offset_hz,
        capture_rate_hz: rate as u32,
        decimation: full_rate::of_manual_channel(state),
    })
}

/// Cheap enough to obtain while streaming. Constructing the full preview
/// plan and its FFT belongs on a worker, never on the receiver or GTK thread.
pub(in crate::controller) fn inspect_range(state: &DspState) -> Result<RangeReceiver, Preflight> {
    inspect(state).map(|(receiver, _)| receiver)
}

/// Also says for the log why the receiver is unavailable, if it is.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn inspect(state: &DspState) -> Result<(RangeReceiver, Option<StopReason>), Preflight> {
    let geometry = geometry(state)?;
    let center_hz = state.center_freq as u64;
    let unavailable = match plan::check_source(state, state.source_id, center_hz) {
        Err(error) => {
            let text = match error {
                plan::StartError::NoiseReduction => {
                    "Turn off FM IF noise reduction to search".into()
                }
                plan::StartError::Busy => {
                    "Stop the active scanner, decoder or satellite capture first".into()
                }
                _ => error.to_string(),
            };
            Some((error.name(), text))
        }
        Ok(()) if !state.radio.any_squelch_preference() => Some((
            log::SQUELCH_OFF,
            "Enable manual or automatic squelch before starting Range Search".into(),
        )),
        Ok(()) => None,
    };
    let (reason, unavailable) = unavailable.unzip();
    let bands = state
        .source
        .as_ref()
        .ok_or(Preflight::Unavailable)?
        .tuner_bands()
        .to_vec();
    let receiver = RangeReceiver {
        geometry,
        center_hz,
        bands,
        unavailable,
    };
    Ok((receiver, reason))
}

/// The panel's status line when the receiver ends the search.
pub(super) const RECEIVER_LOST: &str = "Range Search lost the receiver";

impl Search {
    pub(super) fn center(&self) -> u64 {
        self.plan.windows()[self.sweep.status().visit.window].center_hz
    }

    /// A receiver for the window of `visit`, if the plan still holds.
    fn receiver(&self, state: &DspState, visit: Visit) -> Result<ClusterReceiver, Refusal> {
        self.plan
            .validate(
                self.grid,
                geometry(state).map_err(Refusal::of(log::RECEIVER_CHANGED))?,
                self.sweep.lockouts(),
            )
            .map_err(Refusal::of(log::RECEIVER_CHANGED))?;
        let mut receiver = self
            .plan
            .receiver(visit.window, self.config)
            .map_err(Refusal::of(PLAN_REJECTED))?;
        if self.identify_ctcss {
            receiver.enable_ctcss_tap();
        }
        Ok(receiver)
    }

    #[allow(clippy::cast_precision_loss, reason = "panel centers fit in u32")]
    fn enter(
        &mut self,
        state: &mut DspState,
        tx: &Tx,
        current: Option<Continuity>,
    ) -> Result<Continuity, Refusal> {
        let visit = self.sweep.status().visit;
        let receiver = self.receiver(state, visit)?;
        state.bufs.audio.clear();
        state
            .bufs
            .audio
            .reserve(receiver.max_frames_per_read(state.bufs.iq.len()));
        self.output.check().map_err(Refusal::of(CLIENT_GONE))?;
        let window = &self.plan.windows()[visit.window];
        let center = window.center_hz as f64;
        let marker = match current {
            Some(marker) if center.to_bits() == state.center_freq.to_bits() => marker,
            _ => super::confirm_stream(state, tx, center, true).map_err(|e| {
                let reason = self.log.hop_failed(state, window.center_hz);
                Refusal::of(reason)(e)
            })?,
        };
        let changed = Refusal::of(log::RECEIVER_CHANGED);
        if geometry(state).map_err(|e| changed(e.to_string()))? != self.geometry {
            return Err(changed("Receiver changed during Range Search tune".into()));
        }
        self.settling = Some(receiver);
        self.output
            .window(
                visit,
                window,
                self.plan.windows().len(),
                state.frontend.effective_sample_rate(),
            )
            .map_err(Refusal::of(RECEIVE_FAILED))?;
        self.log_arrived();
        Ok(marker)
    }

    pub(super) fn push(
        &mut self,
        state: &mut DspState,
        tx: &Tx,
        input: &[sdr_types::Complex],
    ) -> Result<Option<Continuity>, String> {
        self.log.tick(state);
        self.output.check()?;
        let visit = self.sweep.status().visit;
        if let Some(receiver) = self.settling.take() {
            self.sweep
                .settled(visit, receiver)
                .map_err(|e| e.to_string())?;
            self.output.status(self.sweep.status())?;
        }
        let mut result = Ok(());
        let status = self
            .sweep
            .push(visit, input, |update, block| {
                if result.is_ok() {
                    self.log.heard(state, update, &block, &self.output);
                    result = self.output.route(state, update.status, &block);
                }
            })
            .map_err(|e| e.to_string())?;
        result?;
        if !state.bufs.audio.is_empty() {
            audio::play(state, tx, state.bufs.audio.len());
        }
        if status.phase == Phase::Tuning {
            self.log.hop(state);
            let entered = self.enter(state, tx, None);
            return entered.map(Some).map_err(|e| self.log.fail(e));
        }
        Ok(None)
    }

    pub(super) fn finish(mut self, state: &mut DspState, event: ClusterEvent) {
        let status = self.sweep.status();
        let _ = self.output.end(state, true);
        let terminal = match event {
            ClusterEvent::Failed(reason) => Event::Failed(reason),
            _ if status.phase == Phase::Empty => Event::Empty,
            _ => Event::Stopped,
        };
        if let Err(error) = self.output.send(status.visit, terminal) {
            tracing::warn!(error, "Range Search ended without a subscriber");
        }
    }

    /// Plan the windows without what is locked out.
    fn replan(&mut self, state: &DspState, visit: Visit) -> Result<(), String> {
        let lockouts = self.sweep.lockouts().clone();
        self.plan = RangePlan::new(self.grid, self.geometry, &lockouts, self.center())
            .map_err(|e| e.to_string())?;
        let bands = state
            .source
            .as_ref()
            .ok_or("Receiver unavailable")?
            .tuner_bands();
        crate::messages::validate_bands(bands, &self.plan).map_err(|e| e.to_string())?;
        self.sweep
            .replan(
                visit,
                self.plan.windows().iter().map(SearchWindow::channels_hz),
                &lockouts,
            )
            .map_err(|e| e.to_string())
    }

    fn control(
        &mut self,
        state: &mut DspState,
        tx: &Tx,
        command: Command,
        marker: &mut Continuity,
        settle: &mut usize,
    ) -> Result<(), String> {
        let update = self.sweep.command(command);
        self.log_command(command, update);
        let Some(update) = update else {
            return Ok(());
        };
        if update.retired.is_some() {
            self.output.end(state, true)?;
            state.bufs.audio.clear();
        }
        let status = update.status;
        if let Command::Lockout(target) = command {
            self.output
                .send(status.visit, Event::LockedOut(target.frequency_hz))?;
        }
        match status.phase {
            Phase::NeedsPlan => {
                let replanned = self.replan(state, status.visit);
                replanned.map_err(|e| self.log.fail(Refusal::of(PLAN_REJECTED)(e)))?;
                self.log_replanned(state);
                let entered = self.enter(state, tx, Some(*marker));
                *marker = entered.map_err(|e| self.log.fail(e))?;
                *settle = super::settle_samples(state.frontend.effective_sample_rate());
            }
            Phase::Empty | Phase::Stopped => (),
            _ => self.output.status(status)?,
        }
        Ok(())
    }
}

pub(in crate::controller) fn range_command(state: &mut DspState, tx: &Tx, command: Command) {
    let Some(mut session) = state.scan.cluster.take() else {
        return;
    };
    let Scan::Range(search) = &mut session.scan else {
        state.scan.cluster = Some(session);
        return;
    };
    let result = search.control(
        state,
        tx,
        command,
        &mut session.continuity,
        &mut session.settle,
    );
    let terminal = match search.sweep.status().phase {
        Phase::Stopped => Some(SWITCHED_OFF),
        Phase::Empty => Some(ChangeReason::LockedOut.name()),
        _ => None,
    };
    state.scan.cluster = Some(session);
    if let Err(error) = result {
        let _ = super::finish(state, tx, ClusterEvent::Failed(error), RECEIVE_FAILED);
    } else if let Some(reason) = terminal {
        let _ = super::stop(state, tx, reason);
    }
}

pub(in crate::controller) fn range_lost(state: &mut DspState, tx: &Tx) {
    if super::range_active(state) {
        let event = ClusterEvent::Failed(RECEIVER_LOST.into());
        super::abandon(state, tx, event, SOURCE_STOPPED);
    }
}

pub(in crate::controller) fn ready_to_read(state: &mut DspState, tx: &Tx) -> bool {
    let Some(Session {
        scan: Scan::Range(search),
        ..
    }) = &state.scan.cluster
    else {
        return true;
    };
    let result = search.output.check().map_err(String::from).and_then(|()| {
        if geometry(state).map_err(|e| e.to_string())? != search.geometry
            || !plan::same_display_center(state.center_freq, search.center())
        {
            Err("Range Search receiver changed".into())
        } else {
            Ok(())
        }
    });
    if let Err(message) = result {
        let mut reason = log::RECEIVER_CHANGED;
        if search.output.check().is_err() {
            let _ = tx.send(DspToUi::Error(message.clone()));
            reason = CLIENT_GONE;
        }
        let _ = super::finish(state, tx, ClusterEvent::Failed(message), reason);
        return false;
    }
    true
}
