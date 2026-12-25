//! Apply the catcher's actions through the same tuning path as manual
//! station selection. This keeps the mode dropdown in sync with the DSP
//! so a satellite retune can reliably switch away from WEFAX.

use std::rc::Rc;

use gtk4::glib;
use libadwaita as adw;
use sdr_types::DemodMode;

use super::{TuneCtx, WEFAX_TUNE_BANDWIDTH_HZ, handoff, tune_to_target};
use crate::messages::UiToDsp;
use crate::sidebar::wefax_catcher::Action;

pub(super) struct WefaxDeps {
    pub(super) tune: TuneCtx,
    pub(super) parent_provider: Rc<dyn Fn() -> Option<gtk4::Window>>,
    pub(super) toast_overlay: glib::WeakRef<adw::ToastOverlay>,
}

pub(in crate::window) fn finish_tune(
    ctx: &TuneCtx,
    id: u64,
    result: Result<(), String>,
) -> Result<(), String> {
    let state = &ctx.state;
    let Some(tune) = state.wefax_catcher.borrow_mut().finish_live_tune(id) else {
        return Ok(());
    };
    // The pre-scan Airspy reply was delivered before this one. Any
    // outstanding manual request now belongs to the user's next tune.
    if let Some(original_id) = tune.cancelled_from
        && state
            .airspy_request
            .get()
            .is_some_and(|r| r.id != original_id)
    {
        state
            .wefax_catcher
            .borrow_mut()
            .await_manual_tune(original_id, result.is_ok() || !tune.first);
        return result.map_err(|reason| format!("WEFAX scan stopped. {reason}"));
    }
    if state.satellite_owns_receiver() {
        // No competing tune or mode change while the satellite request is
        // in flight. Its rejection must still leave us a tune to restore.
        state.wefax_catcher.borrow_mut().defer_restore();
        return result.map_err(|reason| format!("WEFAX scan stopped. {reason}"));
    }
    if let Err(reason) = result {
        // On a first rejection we never moved. In particular, do not
        // enqueue a restore on a disconnected or listen-only session.
        if let Some(saved) = handoff::disable(state)
            && !tune.first
        {
            handoff::restore_tune(ctx, &saved);
        }
        return Err(format!("WEFAX scan stopped. {reason}"));
    }
    if tune.cancelled_from.is_some() {
        super::cancel_scan(ctx);
        return Ok(());
    }
    handoff::forget_signal(state);
    super::super::apply_tune_target(
        ctx,
        tune.freq_hz,
        DemodMode::Wefax,
        WEFAX_TUNE_BANDWIDTH_HZ,
        "WEFAX scan",
        false,
    );
    Ok(())
}

/// A lost dwell is inconclusive, even on the last channel. Restore the
/// original tune through the normal replay queue while disconnected.
pub(in crate::window) fn on_connection_change(
    ctx: &TuneCtx,
    connection: &sdr_types::RtlTcpConnectionState,
) -> bool {
    let state = &ctx.state;
    if !state.wefax_catcher.borrow().needs_live_signal()
        || matches!(
            connection,
            sdr_types::RtlTcpConnectionState::Connected {
                granted_role: None | Some(true),
                ..
            }
        )
    {
        return false;
    }
    if state.satellite_owns_receiver() {
        state.wefax_catcher.borrow_mut().defer_restore();
        return true;
    }
    if let Some(saved) = handoff::disable(state) {
        state.send_dsp(UiToDsp::ResetWefaxDecoder);
        handoff::restore_tune(ctx, &saved);
    }
    true
}

pub(super) fn interpret_wefax_action(deps: &WefaxDeps, action: Action) {
    let state = &deps.tune.state;
    match action {
        Action::Tune(freq_hz) => tune_to_target(
            &deps.tune,
            freq_hz,
            DemodMode::Wefax,
            WEFAX_TUNE_BANDWIDTH_HZ,
            "WEFAX auto-catch",
        ),
        Action::ResetDecoder => {
            handoff::forget_signal(state);
            state.send_dsp(UiToDsp::ResetWefaxDecoder);
        }
        Action::OpenViewer => {
            crate::wefax_viewer::open_wefax_viewer_if_needed(&deps.parent_provider, state);
        }
        // WefaxImageComplete already saves each chart, including manual reception.
        Action::SavePng(_) => {}
        Action::RestoreTune(saved) => handoff::restore_tune(&deps.tune, &saved),
        Action::Toast(msg) => {
            if let Some(overlay) = deps.toast_overlay.upgrade() {
                overlay.add_toast(crate::viewer::plain_toast(&msg));
            }
        }
    }
}
