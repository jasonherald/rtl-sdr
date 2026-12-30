//! A reply that carries a lost connection takes effect without a text. The
//! receiver's own message has said it (#1057).
use super::*;
use crate::messages::SatelliteTuneError;
use crate::window::satellites;
use sdr_types::SourceError;

/// The titles of the toasts that `overlay` shows.
fn toasts(overlay: &adw::ToastOverlay) -> Vec<String> {
    fn collect(widget: &gtk4::Widget, titles: &mut Vec<String>) {
        if let Some(label) = widget.downcast_ref::<gtk4::Label>()
            && !label.text().is_empty()
        {
            titles.push(label.text().into());
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            collect(&widget, titles);
            child = widget.next_sibling();
        }
    }
    let mut titles = Vec::new();
    collect(overlay.upcast_ref(), &mut titles);
    titles
}

/// A dispatcher whose receiver plays, with an empty screen of its own.
fn playing() -> (DspEventCtx, mpsc::Receiver<UiToDsp>, adw::ToastOverlay) {
    let (tune, rx) = receiver();
    save_source_device_index(&tune.state.config, DEVICE_AIRSPY);
    tune.state.is_running.set(true);
    let ctx = rate_dispatcher(tune, &sidebar::build_panels());
    let overlay = adw::ToastOverlay::new();
    ctx.toast_overlay_weak.set(Some(&overlay));
    (ctx, rx, overlay)
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_satellite_reply_stops_playback_and_shows_only_what_was_not_told() {
    adw::init().expect("GTK display");
    let lost = SourceError::Disconnected {
        cause: "gone".into(),
    };
    let failed = SourceError::ReadFailed("USB reset".into());
    for (error, expected) in [
        (lost, vec![]),
        (
            failed,
            vec!["Satellite tune failed: read failed: USB reset"],
        ),
    ] {
        let (ctx, _rx, overlay) = playing();
        ctx.state.demod_mode.set(sdr_types::DemodMode::Wefax);
        ctx.state.wefax_enabled.set(true);
        satellites::dispatch_start(&ctx.state, vec![lrpt_pass()], &|_| {
            unreachable!("no confirmation")
        });
        let reply = Err(SatelliteTuneError::Source(error));
        handle_dsp_message(DspToUi::SatelliteTuneResult(reply), &ctx);
        assert!(!ctx.state.is_running.get());
        assert_eq!(toasts(&overlay), expected);
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_wefax_reply_ends_the_scan_and_shows_only_what_was_not_told() {
    adw::init().expect("GTK display");
    for (told, expected) in [(true, vec![]), (false, vec!["WEFAX scan stopped. gone"])] {
        let (ctx, _rx, overlay) = playing();
        ctx.state.wefax_enabled.set(true);
        let id = request_scan(&ctx.state);
        let result = Err("gone".into());
        handle_dsp_message(DspToUi::WefaxTuneResult { id, result, told }, &ctx);
        assert!(!ctx.state.wefax_enabled.get());
        assert_eq!(toasts(&overlay), expected);
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_lost_scanner_tune_switches_the_scanner_off_with_or_without_a_text() {
    adw::init().expect("GTK display");
    for (text, expected) in [
        (None, vec![]),
        (Some("Scanner stopped."), vec!["Scanner stopped."]),
    ] {
        let (ctx, _rx, overlay) = playing();
        ctx.scanner_panel.master_switch.set_active(true);
        let message = text.map(str::to_owned);
        handle_dsp_message(DspToUi::ScannerTuneLost(message), &ctx);
        assert!(!ctx.scanner_panel.master_switch.is_active());
        assert_eq!(toasts(&overlay), expected);
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn an_acars_reply_ends_the_wait_and_shows_only_what_was_not_told() {
    use sdr_core::acars_airband_lock::AcarsEnableError;
    adw::init().expect("GTK display");
    let refused = || AcarsEnableError::SourceRetuneFailed("USB reset".into());
    let refusal = "ACARS: source rejected airband-lock retune: USB reset";
    // The overlay shows one toast at a time, the first one first.
    let aborted = "Pass METEOR-M2 4 aborted: ACARS disengage failed";
    for (error, pass_waits, expected) in [
        (AcarsEnableError::ReceiverLost, false, vec![]),
        (AcarsEnableError::ReceiverLost, true, vec![]),
        (refused(), false, vec![refusal]),
        (refused(), true, vec![aborted]),
    ] {
        let (ctx, _rx, overlay) = playing();
        ctx.state.acars_pending.set(true);
        let waiting = pass_waits.then(|| vec![lrpt_pass()]);
        ctx.state.pending_aos_actions.replace(waiting);
        handle_dsp_message(DspToUi::AcarsEnabledChanged(Err(error)), &ctx);
        assert!(!ctx.state.acars_pending.get());
        assert!(ctx.state.pending_aos_actions.borrow().is_none());
        assert_eq!(toasts(&overlay), expected);
    }
}
