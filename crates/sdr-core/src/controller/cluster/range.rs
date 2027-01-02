//! Receiver side of Range Search. Plan only against confirmed DSP state.
//! The source applies converter correction exactly once, at tune time.
use super::super::transcription;
use super::{
    ClusterEvent, Continuity, DspState, DspToUi, SWITCHED_OFF, Scan, Session, SourceType, audio,
    bias, full_rate, log, mpsc, plan,
};
use crate::messages::{
    RangeEventKind as Event, RangePreflightError as Preflight, RangeReceiver, RangeRequest,
};
use sdr_scanner::{
    cluster::{ClusterConfig, ClusterReceiver},
    range::{
        FrequencyGrid,
        sweep::{Command, Phase, RangeSweep, Visit},
        windows::{RangePlan, ReceiverGeometry, SearchWindow},
    },
};

mod routing;
use routing::Output;

pub(super) struct Search {
    grid: FrequencyGrid,
    geometry: ReceiverGeometry,
    config: ClusterConfig,
    identify_ctcss: bool,
    plan: RangePlan,
    sweep: RangeSweep,
    settling: Option<ClusterReceiver>,
    output: Output,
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
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(in crate::controller) fn inspect_range(state: &DspState) -> Result<RangeReceiver, Preflight> {
    let geometry = geometry(state)?;
    let center_hz = state.center_freq as u64;
    let unavailable = match plan::check_source(state, state.source_id, center_hz) {
        Err(plan::StartError::NoiseReduction) => {
            Some("Turn off FM IF noise reduction to search".into())
        }
        Err(plan::StartError::Busy) => {
            Some("Stop the active scanner, decoder or satellite capture first".into())
        }
        Err(error) => Some(error.to_string()),
        Ok(()) if !state.radio.any_squelch_preference() => {
            Some("Enable manual or automatic squelch before starting Range Search".into())
        }
        Ok(()) => None,
    };
    let bands = state
        .source
        .as_ref()
        .ok_or(Preflight::Unavailable)?
        .tuner_bands()
        .to_vec();
    Ok(RangeReceiver {
        geometry,
        center_hz,
        bands,
        unavailable,
    })
}

fn prepare(
    state: &mut DspState,
    request: &mut RangeRequest,
) -> Result<(ReceiverGeometry, ClusterConfig, RangePlan), String> {
    if state
        .scan
        .last_range_session
        .is_some_and(|id| id >= request.session)
    {
        return Err("Range Search request expired. Start a new session".into());
    }
    state.scan.last_range_session = Some(request.session);
    let receiver = inspect_range(state).map_err(|e| e.to_string())?;
    if let Some(reason) = receiver.unavailable {
        return Err(reason);
    }
    if receiver.geometry.source_id != request.source_id.0
        || receiver.center_hz != request.center_hz
        || request
            .preview
            .as_ref()
            .is_some_and(|old| old.receiver != receiver)
    {
        return Err("Receiver changed. Check the updated preview and start again".into());
    }
    let geometry = receiver.geometry;
    let plan = if let Some(preview) = request.preview.take() {
        preview
            .plan
            .validate(request.grid, geometry, &request.locked)
            .map_err(|e| e.to_string())?;
        preview.plan
    } else {
        // Direct controller clients may start without an interactive preview.
        receiver
            .plan(request.grid, &request.locked)
            .map_err(|e| e.to_string())?
            .plan
    };
    Ok((geometry, plan::profile(state, false), plan))
}

pub(in crate::controller) fn start_range(state: &mut DspState, tx: &Tx, mut request: RangeRequest) {
    let prepared = prepare(state, &mut request);
    let visit = Visit {
        session: request.session,
        serial: 0,
        window: 0,
    };
    let output = Output::new(
        request.source_id,
        request.events,
        request.grid.settings().bandwidth_hz,
    );
    let (geometry, config, plan) = match prepared {
        Ok(p) => p,
        Err(reason) => {
            let _ = output.send(visit, Event::Rejected(reason));
            return;
        }
    };
    if plan.windows().is_empty() {
        let _ = output.send(visit, Event::Empty);
        return;
    }
    let sweep = match RangeSweep::new(
        request.session,
        request.grid,
        plan.windows().iter().map(SearchWindow::channels_hz),
        &request.locked,
    ) {
        Ok(sweep) => sweep,
        Err(error) => {
            let _ = output.send(visit, Event::Rejected(error.to_string()));
            return;
        }
    };
    let search = Box::new(Search {
        grid: request.grid,
        geometry,
        config,
        identify_ctcss: request.identify_ctcss,
        plan,
        sweep,
        settling: None,
        output,
    });
    begin(state, tx, search);
}

/// The panel's status line when the receiver ends the search.
pub(super) const RECEIVER_LOST: &str = "Range Search lost the receiver";

fn begin(state: &mut DspState, tx: &Tx, mut search: Box<Search>) {
    let visit = search.sweep.status().visit;
    let home = state.center_freq;
    match search.enter(state, tx, None) {
        Ok(continuity) => {
            super::handoff(state, tx);
            state.scan.cluster = Some(Session {
                home,
                parked: None,
                continuity,
                scan: Scan::Range(search),
                settle: super::settle_samples(state.frontend.effective_sample_rate()),
            });
        }
        Err(error) => {
            let mut reason = super::restore(state, tx, home).err().unwrap_or(error);
            if bias::lost_told(state) {
                reason = RECEIVER_LOST.into();
            }
            let _ = search.output.send(visit, Event::Rejected(reason));
        }
    }
}

impl Search {
    pub(super) fn center(&self) -> u64 {
        self.plan.windows()[self.sweep.status().visit.window].center_hz
    }

    #[allow(clippy::cast_precision_loss, reason = "panel centers fit in u32")]
    fn enter(
        &mut self,
        state: &mut DspState,
        tx: &Tx,
        current: Option<Continuity>,
    ) -> Result<Continuity, String> {
        let visit = self.sweep.status().visit;
        self.plan
            .validate(
                self.grid,
                geometry(state).map_err(|e| e.to_string())?,
                self.sweep.lockouts(),
            )
            .map_err(|e| e.to_string())?;
        let window = &self.plan.windows()[visit.window];
        let mut receiver = self
            .plan
            .receiver(visit.window, self.config)
            .map_err(|e| e.to_string())?;
        if self.identify_ctcss {
            receiver.enable_ctcss_tap();
        }
        state.bufs.audio.clear();
        state
            .bufs
            .audio
            .reserve(receiver.max_frames_per_read(state.bufs.iq.len()));
        self.output.check()?;
        let center = window.center_hz as f64;
        let marker = match current {
            Some(marker) if center.to_bits() == state.center_freq.to_bits() => marker,
            _ => super::confirm_stream(state, tx, center, true).map_err(|e| e.to_string())?,
        };
        if geometry(state).map_err(|e| e.to_string())? != self.geometry {
            return Err("Receiver changed during Range Search tune".into());
        }
        self.settling = Some(receiver);
        self.output.window(
            visit,
            window,
            self.plan.windows().len(),
            state.frontend.effective_sample_rate(),
        )?;
        Ok(marker)
    }

    pub(super) fn push(
        &mut self,
        state: &mut DspState,
        tx: &Tx,
        input: &[sdr_types::Complex],
    ) -> Result<Option<Continuity>, String> {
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
                    result = self.output.route(state, update.status, &block);
                }
            })
            .map_err(|e| e.to_string())?;
        result?;
        if !state.bufs.audio.is_empty() {
            audio::play(state, tx, state.bufs.audio.len());
        }
        if status.phase == Phase::Tuning {
            return self.enter(state, tx, None).map(Some);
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

    fn control(
        &mut self,
        state: &mut DspState,
        tx: &Tx,
        command: Command,
        marker: &mut Continuity,
        settle: &mut usize,
    ) -> Result<(), String> {
        let Some(update) = self.sweep.command(command) else {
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
                        status.visit,
                        self.plan.windows().iter().map(SearchWindow::channels_hz),
                        &lockouts,
                    )
                    .map_err(|e| e.to_string())?;
                *marker = self.enter(state, tx, Some(*marker))?;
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
    let terminal = matches!(search.sweep.status().phase, Phase::Stopped | Phase::Empty);
    state.scan.cluster = Some(session);
    if let Err(error) = result {
        let _ = super::finish(state, tx, ClusterEvent::Failed(error), log::RECEIVE_FAILED);
    } else if terminal {
        let _ = super::stop(state, tx, SWITCHED_OFF);
    }
}

pub(in crate::controller) fn range_lost(state: &mut DspState, tx: &Tx) {
    if super::range_active(state) {
        let event = ClusterEvent::Failed(RECEIVER_LOST.into());
        super::abandon(state, tx, event, log::RECEIVE_FAILED);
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
        if search.output.check().is_err() {
            let _ = tx.send(DspToUi::Error(message.clone()));
        }
        let _ = super::finish(
            state,
            tx,
            ClusterEvent::Failed(message),
            log::RECEIVE_FAILED,
        );
        return false;
    }
    true
}
