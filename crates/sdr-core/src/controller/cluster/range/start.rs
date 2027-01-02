//! From the request for a search to its first window, or to the refusal.
use super::super::{log::PLAN_REJECTED, plan};
use super::log::{self, SearchLog};
use super::{
    Event, Output, RECEIVER_LOST, Scan, Search, SearchWindow, Session, Tx, Visit, bias, inspect,
};
use crate::controller::DspState;
use crate::controller::scanner::log::StopReason;
use crate::messages::RangeRequest;
use sdr_scanner::{
    cluster::ClusterConfig,
    range::{
        sweep::RangeSweep,
        windows::{RangePlan, ReceiverGeometry},
    },
};

/// Why a search does not start or go on: for the log, and for the panel.
pub(super) struct Refusal {
    pub(super) reason: StopReason,
    pub(super) text: String,
}

impl Refusal {
    /// For `map_err`.
    pub(super) fn of<E: ToString>(reason: StopReason) -> impl Fn(E) -> Self {
        move |error| Self {
            reason,
            text: error.to_string(),
        }
    }
}

fn prepare(
    state: &mut DspState,
    request: &mut RangeRequest,
) -> Result<(ReceiverGeometry, ClusterConfig, RangePlan), Refusal> {
    if state
        .scan
        .last_range_session
        .is_some_and(|id| id >= request.session)
    {
        let expired = Refusal::of(log::REQUEST_EXPIRED);
        return Err(expired("Range Search request expired. Start a new session"));
    }
    state.scan.last_range_session = Some(request.session);
    let (receiver, refused) =
        inspect(state).map_err(|e| Refusal::of(log::preflight_reason(&e))(e))?;
    if let Some((reason, text)) = refused.zip(receiver.unavailable.clone()) {
        return Err(Refusal { reason, text });
    }
    if receiver.geometry.source_id != request.source_id.0
        || receiver.center_hz != request.center_hz
        || request
            .preview
            .as_ref()
            .is_some_and(|old| old.receiver != receiver)
    {
        let changed = Refusal::of(log::RECEIVER_CHANGED);
        return Err(changed(
            "Receiver changed. Check the updated preview and start again",
        ));
    }
    let geometry = receiver.geometry;
    let plan = match request.preview.take() {
        Some(preview) => preview
            .plan
            .validate(request.grid, geometry, &request.locked)
            .map(|()| preview.plan)
            .map_err(Refusal::of(PLAN_REJECTED)),
        // Direct controller clients may start without an interactive preview.
        None => receiver
            .plan(request.grid, &request.locked)
            .map(|preview| preview.plan)
            .map_err(Refusal::of(PLAN_REJECTED)),
    };
    Ok((geometry, plan::profile(state, false), plan?))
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
    let prepared = prepared.and_then(|(geometry, config, plan)| {
        let windows = plan.windows().iter().map(SearchWindow::channels_hz);
        let sweep = RangeSweep::new(request.session, request.grid, windows, &request.locked)
            .map_err(Refusal::of(PLAN_REJECTED))?;
        Ok((geometry, config, plan, sweep))
    });
    let (geometry, config, plan, sweep) = match prepared {
        Ok(p) => p,
        Err(Refusal { reason, text }) => {
            log::not_started(reason);
            let _ = output.send(visit, Event::Rejected(text));
            return;
        }
    };
    if plan.windows().is_empty() {
        log::nothing_to_scan(request.grid, request.locked.len());
        let _ = output.send(visit, Event::Empty);
        return;
    }
    let search = Box::new(Search {
        grid: request.grid,
        geometry,
        config,
        identify_ctcss: request.identify_ctcss,
        plan,
        sweep,
        settling: None,
        output,
        log: SearchLog::new(state, geometry),
    });
    begin(state, tx, search);
}

fn begin(state: &mut DspState, tx: &Tx, mut search: Box<Search>) {
    let visit = search.sweep.status().visit;
    let home = state.center_freq;
    match search.enter(state, tx, None) {
        Ok(continuity) => {
            super::super::handoff(state, tx);
            search.log_started();
            state.scan.cluster = Some(Session {
                home,
                parked: None,
                continuity,
                scan: Scan::Range(search),
                settle: super::super::settle_samples(state.frontend.effective_sample_rate()),
            });
        }
        Err(Refusal { reason, text }) => {
            search.log_refused(reason);
            let mut text = super::super::restore(state, tx, home).err().unwrap_or(text);
            if bias::lost_told(state) {
                text = RECEIVER_LOST.into();
            }
            let _ = search.output.send(visit, Event::Rejected(text));
        }
    }
}
