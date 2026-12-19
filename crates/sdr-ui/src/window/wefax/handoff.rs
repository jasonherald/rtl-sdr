//! Coordinate the two automatic users of the receiver on the GTK thread.
//! Only an actual satellite recording takes priority over WEFAX (#916).

use super::{AppState, SavedTune, TuneCtx, refresh_status_label, tune_to_target};
use crate::messages::{UiToDsp, WefaxState};

/// Forget cached edges from the old channel. Keep the last rendered
/// chart available for inspection until new lines arrive.
pub(super) fn forget_signal(state: &AppState) {
    state.wefax_present.set(false);
    state.wefax_last_state.set(WefaxState::Idle);
    if let Some(view) = state.wefax_viewer.borrow().as_ref() {
        view.set_state_label(WefaxState::Idle);
    }
}

/// Stop synchronously. A pending timer must never restore over a manual
/// tune or a satellite recording. The DSP already resets on source stop.
pub(super) fn disable(state: &AppState) -> Option<SavedTune> {
    state.wefax_enabled.set(false);
    let saved = state.wefax_catcher.borrow_mut().release_tune();
    forget_signal(state);
    if let Some(handles) = state.wefax_panel_handles.borrow().as_ref() {
        handles.suppress_switch_notify.set(true);
        handles.enable_switch.set_active(false);
        handles.suppress_switch_notify.set(false);
    }
    refresh_status_label(state);
    saved
}

pub(in crate::window) fn on_source_stopped(ctx: &TuneCtx) {
    if let Some(saved) = disable(&ctx.state) {
        restore_tune(ctx, &saved);
    }
}

/// Restore even a non-default bandwidth and an off-centre carrier.
pub(super) fn restore_tune(ctx: &TuneCtx, saved: &SavedTune) {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the tune came from a non-negative, whole-Hz frequency selector"
    )]
    let freq_hz = saved.center_hz as u64;
    tune_to_target(
        ctx,
        freq_hz,
        saved.demod_mode,
        saved.bandwidth_hz,
        "WEFAX restore",
    );
    ctx.state.dispatch_vfo_offset(saved.vfo_offset_hz);
}

/// The recorder must restore the user's original tune even if auto-catch
/// is cancelled while paused. Never snapshot a temporary scan channel.
pub(in crate::window) fn original_tune(
    state: &AppState,
    bandwidth_hz: f64,
    vfo_offset_hz: f64,
) -> SavedTune {
    if state.wefax_enabled.get() {
        return state.wefax_saved_tune.borrow().clone();
    }
    SavedTune {
        center_hz: state.center_frequency.get(),
        demod_mode: state.demod_mode.get(),
        bandwidth_hz,
        vfo_offset_hz,
    }
}

/// Called before the recorder's first retune, including deferred AOS
/// actions after an ACARS disengage. Do not tune back to HF here.
pub(in crate::window) fn begin_satellite_pass(state: &AppState) {
    state.satellite_pass_active.set(true);
    let was_scanning = state.wefax_catcher.borrow_mut().release_tune().is_some();
    if was_scanning || state.demod_mode.get() == sdr_types::DemodMode::Wefax {
        state.send_dsp(UiToDsp::ResetWefaxDecoder);
    }
    forget_signal(state);
    refresh_status_label(state);
}

/// Only release after the recorder has applied its restore. If it is
/// stopping playback, disarm before the asynchronous `SourceStopped` echo.
pub(in crate::window) fn end_satellite_pass(state: &AppState, was_running: bool) {
    if !state.satellite_pass_active.replace(false) {
        return;
    }
    if !was_running || !state.is_running.get() {
        disable(state);
    } else {
        refresh_status_label(state);
    }
}
