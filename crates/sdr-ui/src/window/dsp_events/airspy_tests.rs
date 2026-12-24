use super::*;
use crate::messages::UiToDsp;
use crate::sidebar::source_panel::{DEVICE_AIRSPY, DEVICE_RTLSDR, save_source_device_index};
use crate::window::{ScannerForceDisable, TuneCtx};
use std::sync::{Arc, mpsc};

fn receiver() -> (TuneCtx, mpsc::Receiver<UiToDsp>) {
    let (tx, rx) = mpsc::channel();
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let state = AppState::new_shared(tx, Arc::new(config));
    let panels = sidebar::build_panels();
    let (_, spectrum) = spectrum::build_spectrum_view(state.ui_tx.clone());
    let ctx = TuneCtx {
        state,
        freq_selector: header::build_frequency_selector(),
        demod_dropdown: header::build_demod_selector().0,
        spectrum_handle: Rc::new(spectrum),
        scanner_force_disable: Rc::new(ScannerForceDisable {
            master_switch: panels.scanner.master_switch.downgrade(),
            toast_overlay: glib::WeakRef::new(),
        }),
        bandwidth_row: panels.radio.bandwidth_row.clone(),
        radio_panel: panels.radio,
        status_bar: Rc::new(crate::status_bar::build_status_bar()),
    };
    (ctx, rx)
}

fn assert_display(ctx: &TuneCtx, center: f64, offset: f64, dial: u64) {
    assert_eq!(ctx.state.center_frequency.get(), center);
    assert_eq!(ctx.spectrum_handle.center_frequency(), center);
    assert_eq!(ctx.spectrum_handle.vfo_offset_hz(), offset);
    assert_eq!(ctx.freq_selector.frequency(), dial);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn airspy_rejection_only_restores_the_latest_request_on_the_selected_source() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    save_source_device_index(&ctx.state.config, DEVICE_AIRSPY);
    let request = |hz: u32| {
        let freq = f64::from(hz);
        ctx.state.center_frequency.set(freq);
        ctx.spectrum_handle.set_center_frequency(freq);
        ctx.freq_selector.set_frequency(u64::from(hz));
        ctx.state.dispatch_tune(freq);
        rx.try_iter()
            .find_map(|msg| match msg {
                UiToDsp::Tune { id, freq_hz } if freq_hz.to_bits() == freq.to_bits() => Some(id),
                _ => None,
            })
            .unwrap()
    };
    let first = request(107_000_000);
    request(108_000_000);
    let retry = request(107_000_000);
    assert_ne!(first, retry);
    let reject = |id| on_airspy_tune_rejected(&ctx, id, 107_000_000.0, 100_000_000.0, 500.0);
    reject(first);
    assert_display(&ctx, 107_000_000.0, 0.0, 107_000_000);
    save_source_device_index(&ctx.state.config, DEVICE_RTLSDR);
    reject(retry);
    assert_display(&ctx, 107_000_000.0, 0.0, 107_000_000);
    save_source_device_index(&ctx.state.config, DEVICE_AIRSPY);
    reject(retry);
    assert_display(&ctx, 100_000_000.0, 500.0, 100_000_500);
}
