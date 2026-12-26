//! Hand the receiver from WEFAX to the auto-recorder only when the
//! running source accepts the pass frequency. The DSP replies in FIFO
//! order and there can be at most one pending batch.

use crate::messages::{SatelliteTuneError, UiToDsp};
use crate::sidebar::satellites_recorder::{Action, Interruption, SavedTune};
use crate::state::{AppState, SatelliteHandoff};
use crate::window::wefax;
use sdr_types::DemodMode;

const HANDOFF_CANCELLED: &str = "receiver handoff cancelled";
const FILTERED_OUT: &str = "excluded by recording filters";

// A start batch begins with the image action and may also start a WAV.
// Recheck the entire batch after either asynchronous handoff. A filter
// change must never suppress finalization of a recording already underway.
fn excluded_start(state: &AppState, actions: &[Action]) -> bool {
    matches!(
        actions.first(),
        Some(Action::StartAutoRecord { norad_id, protocol, .. })
            if !state.auto_recorder.borrow().filters.allows(*norad_id, *protocol)
    )
}

pub(in crate::window) fn dispatch_start(
    state: &AppState,
    actions: Vec<Action>,
    interpret: &dyn Fn(Action),
) {
    if state.stop_pending() && matches!(actions.first(), Some(Action::StartAutoRecord { .. })) {
        cancel_attempt(state, HANDOFF_CANCELLED);
        return;
    }
    if excluded_start(state, &actions) {
        cancel_attempt(state, FILTERED_OUT);
        return;
    }
    if let Some(Action::StartAutoRecord { freq_hz, .. }) = actions.first()
        && state.is_running.get()
        && (state.wefax_enabled.get() || state.demod_mode.get() == DemodMode::Wefax)
    {
        if state.satellite_owns_receiver() {
            return;
        }
        #[allow(
            clippy::cast_precision_loss,
            reason = "satellite downlinks fit exactly in f64"
        )]
        let target = *freq_hz as f64;
        state
            .satellite_handoff
            .replace(SatelliteHandoff::Waiting(actions));
        wefax::on_decoder_state_changed(state);
        if state.ui_tx.send(UiToDsp::TrySatelliteTune(target)).is_err() {
            cancel_attempt(state, HANDOFF_CANCELLED);
        }
        return;
    }
    for action in actions {
        interpret(action);
    }
}

/// Retire an unstarted pass. Otherwise the next tick could emit save
/// actions against live data that never belonged to this attempt.
pub(in crate::window) fn reject_attempt(state: &AppState, reason: &str) {
    state.pass_log.abort(reason);
    state
        .auto_recorder
        .borrow_mut()
        .interrupt(Interruption::Rejected);
}

fn cancel_attempt(state: &AppState, reason: &str) {
    state.satellite_handoff.replace(SatelliteHandoff::Idle);
    reject_attempt(state, reason);
    if state.acars_was_engaged_pre_pass.replace(false) && state.is_running.get() {
        state.send_dsp(UiToDsp::SetAcarsEnabled(true));
    }
    wefax::on_decoder_state_changed(state);
}

pub(in crate::window) fn finish_wefax_handoff(
    state: &AppState,
    result: Result<(), SatelliteTuneError>,
) -> Result<(), String> {
    if !matches!(
        *state.satellite_handoff.borrow(),
        SatelliteHandoff::Waiting(_)
    ) {
        return Ok(());
    }
    if let Err(error) = result {
        if error.stops_playback() {
            state.is_running.set(false);
        }
        cancel_attempt(state, HANDOFF_CANCELLED);
        return Err(error.to_string());
    }
    let Some(interpret) = state
        .recorder_action_interpreter
        .borrow()
        .as_ref()
        .and_then(std::rc::Weak::upgrade)
    else {
        // The DSP has already accepted the pass. Without an interpreter
        // there is no way to finish it or safely resume WEFAX.
        state.request_playback(false);
        cancel_attempt(state, HANDOFF_CANCELLED);
        return Err("Satellite recorder is unavailable".into());
    };
    let SatelliteHandoff::Waiting(actions) =
        state.satellite_handoff.replace(SatelliteHandoff::Confirmed)
    else {
        return Ok(());
    };
    let stopping = state.stop_pending() || !state.is_running.get();
    if stopping || excluded_start(state, &actions) {
        cancel_after_tune(state, stopping);
        return Ok(());
    }
    for action in actions {
        interpret(action);
    }
    state.satellite_handoff.replace(SatelliteHandoff::FromWefax);
    wefax::on_decoder_state_changed(state);
    Ok(())
}

fn cancel_after_tune(state: &AppState, stopping: bool) {
    // The DSP has retuned. A live receiver needs an acknowledged
    // return tune. A stopping source only needs its saved settings.
    wefax::begin_satellite_pass(state);
    let phase = if stopping {
        SatelliteHandoff::Active
    } else {
        state.pass_log.abort(FILTERED_OUT);
        SatelliteHandoff::FromWefax
    };
    state.satellite_handoff.replace(phase);
    finish_interruption(state, Interruption::Tuned);
}

/// An interrupted pass can never restore twice. The receiver remains
/// reserved until all tuning and audio settings have been restored.
pub(in crate::window) fn restore_pass(
    state: &AppState,
    saved: SavedTune,
    restore: impl FnOnce(SavedTune),
) {
    if matches!(
        *state.satellite_handoff.borrow(),
        SatelliteHandoff::FromWefax
    ) {
        if state.is_running.get() {
            state
                .satellite_handoff
                .replace(SatelliteHandoff::Restoring(saved));
            wefax::on_decoder_state_changed(state);
            if state
                .ui_tx
                .send(UiToDsp::RestoreSatelliteTune(saved.freq_hz))
                .is_err()
            {
                state.is_running.set(false);
                finish_restore(state);
            }
            return;
        }
        // SourceStopped has already retired the physical tune.
        state.satellite_handoff.replace(SatelliteHandoff::Active);
    }
    if matches!(
        *state.satellite_handoff.borrow(),
        SatelliteHandoff::Active | SatelliteHandoff::Confirmed
    ) {
        restore(saved);
        wefax::end_satellite_pass(state, saved.was_running);
    }
}

/// The recorder has already finalized the pass. Apply the saved settings
/// exactly once, either mirroring a confirmed live tune or queuing the
/// original frequency for a stopped receiver before its next Start.
pub(in crate::window) fn finish_restore(state: &AppState) {
    let SatelliteHandoff::Restoring(saved) = *state.satellite_handoff.borrow() else {
        return;
    };
    let phase = if state.is_running.get() {
        SatelliteHandoff::Confirmed
    } else {
        SatelliteHandoff::Active
    };
    state.satellite_handoff.replace(phase);
    if let Some(interpret) = state
        .recorder_action_interpreter
        .borrow()
        .as_ref()
        .and_then(std::rc::Weak::upgrade)
    {
        interpret(Action::RestoreTune(saved));
    } else {
        wefax::end_satellite_pass(state, false);
    }
}

/// Source cleanup already closed audio and reset decoding. Run the
/// outstanding save and restore now, retiring this pass before replay.
pub(in crate::window) fn interrupt_on_stop(
    state: &AppState,
    image: Option<sdr_radio::lrpt_image::LrptImage>,
) {
    if matches!(
        *state.satellite_handoff.borrow(),
        SatelliteHandoff::Restoring(_)
    ) {
        finish_restore(state);
    } else if state.satellite_tune_pending() || state.pending_aos_actions.take().is_some() {
        cancel_attempt(state, HANDOFF_CANCELLED);
    } else if state.satellite_owns_receiver() {
        finish_interruption(state, Interruption::Recording(image));
    }
}

/// Both the recording marker and a stopped, empty pass use the same
/// predicted start. The callback clock can differ by the AOS lead time.
pub(super) fn scheduled_lrpt_pass(state: &AppState) -> Option<(u32, jiff::Timestamp)> {
    use crate::sidebar::satellites_panel::norad_id_for_pass;
    use crate::sidebar::satellites_recorder::{PassOutput, State};

    let recorder = state.auto_recorder.borrow();
    let (State::BeforePass {
        pass,
        output: PassOutput::LrptDir(_),
        ..
    }
    | State::Recording {
        pass,
        output: PassOutput::LrptDir(_),
        ..
    }) = recorder.state()
    else {
        return None;
    };
    Some((norad_id_for_pass(pass)?, pass.start))
}

fn finish_interruption(state: &AppState, reason: Interruption) {
    state.pass_log.interrupt();
    // No detached LRPT pixels means no save action or async callback to
    // retire the slot. A finalizing pass still owns its pending callback.
    if matches!(reason, Interruption::Recording(None))
        && let Some(pass) = scheduled_lrpt_pass(state)
    {
        state
            .lrpt_recording_pass
            .borrow_mut()
            .take_if(|p| *p == pass);
        if let Some(attempt) = state.pass_log.take() {
            attempt.finish(0, 0, false);
        }
    }
    let actions = state.auto_recorder.borrow_mut().interrupt(reason);
    let interpret = state
        .recorder_action_interpreter
        .borrow()
        .as_ref()
        .and_then(std::rc::Weak::upgrade);
    if let Some(interpret) = interpret {
        for action in actions {
            interpret(action);
        }
    }
    // A successful save dispatch already moved the attempt to its worker.
    state.pass_log.abort("stopped before save");
    wefax::end_satellite_pass(state, false);
}

#[cfg(test)]
mod tests;
