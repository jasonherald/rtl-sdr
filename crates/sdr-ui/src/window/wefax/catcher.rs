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
