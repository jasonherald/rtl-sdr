//! Shared GTK fixtures for the DSP message dispatcher.
use super::*;
use crate::messages::UiToDsp;
use crate::window::{ScannerForceDisable, TuneCtx};
use std::sync::{Arc, mpsc};

pub(super) fn receiver() -> (TuneCtx, mpsc::Receiver<UiToDsp>) {
    receiver_with_config(&serde_json::json!({}))
}

pub(super) fn receiver_with_config(root: &serde_json::Value) -> (TuneCtx, mpsc::Receiver<UiToDsp>) {
    let (tx, rx) = mpsc::channel();
    let config = sdr_config::ConfigManager::in_memory(root);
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

pub(super) fn dispatcher(tune: TuneCtx, panels: &sidebar::SidebarPanels) -> DspEventCtx {
    let transcript = sidebar::build_transcript_panel(&tune.state.config);
    DspEventCtx {
        spectrum_handle: tune.spectrum_handle.clone(),
        play_button_weak: glib::WeakRef::new(),
        state: tune.state.clone(),
        toast_overlay_weak: glib::WeakRef::new(),
        status_bar: tune.status_bar.clone(),
        gain_row: panels.source.gain_row.clone(),
        agc_row: panels.source.agc_row.clone(),
        record_audio_row: panels.audio.record_audio_row.clone(),
        record_iq_row: panels.source.record_iq_row.clone(),
        radio_panel: panels.radio.clone(),
        scanner_panel: panels.scanner.clone(),
        freq_selector: tune.freq_selector.clone(),
        demod_dropdown: tune.demod_dropdown.clone(),
        sample_rate_row: panels.source.sample_rate_row.clone(),
        airspy_device_row: panels.source.airspy_device_row.clone(),
        bias_tee_row: panels.source.bias_tee_row.clone(),
        converter_offset_row: panels.source.converter_offset_row.clone(),
        config: tune.state.config.clone(),
        decimation_row: panels.source.decimation_row.clone(),
        volume_button: gtk4::ScaleButton::builder().build(),
        rtl_tcp_status_row_weak: glib::WeakRef::new(),
        rtl_tcp_disconnect_button_weak: glib::WeakRef::new(),
        rtl_tcp_retry_button_weak: glib::WeakRef::new(),
        rtl_tcp_role_row_weak: glib::WeakRef::new(),
        rtl_tcp_auth_key_row_weak: glib::WeakRef::new(),
        rtl_tcp_hostname_row_weak: glib::WeakRef::new(),
        rtl_tcp_port_row_weak: glib::WeakRef::new(),
        pending_controller_busy_toasts: Rc::default(),
        network_sink_status_row_weak: glib::WeakRef::new(),
        transcription_enable_row: transcript.enable_row,
        wefax_parent_provider: Rc::new(|| None),
        #[cfg(feature = "sherpa")]
        auto_break_row: transcript.auto_break_row,
        #[cfg(feature = "sherpa")]
        auto_break_min_open_row: transcript.auto_break_min_open_row,
        #[cfg(feature = "sherpa")]
        auto_break_tail_row: transcript.auto_break_tail_row,
        #[cfg(feature = "sherpa")]
        auto_break_min_segment_row: transcript.auto_break_min_segment_row,
        #[cfg(feature = "sherpa")]
        model_row: transcript.model_row,
        tune_ctx: tune,
    }
}

/// Request a new center after a 25 kHz spectrum click. Return before
/// delivering the receiver's VFO reset so tests can control its timing.
pub(in crate::window) fn manual_tune_from_offset(
    center_hz: u64,
    source: u32,
) -> (DspEventCtx, mpsc::Receiver<UiToDsp>) {
    let (tune, rx) = receiver();
    let ctx = dispatcher(tune, &sidebar::build_panels());
    sidebar::source_panel::save_source_device_index(&ctx.state.config, source);
    ctx.state.note_vfo_request(25_000.0);
    handle_dsp_message(DspToUi::VfoOffsetChanged(25_000.0), &ctx);
    ctx.freq_selector.set_frequency(center_hz);
    let center = f64::from(u32::try_from(center_hz).expect("test frequency below 4 GHz"));
    assert!(crate::window::apply_manual_tune(
        center,
        "manual tune",
        &ctx.state,
        &ctx.tune_ctx.scanner_force_disable,
        &ctx.status_bar,
        &ctx.spectrum_handle,
        &ctx.radio_panel,
    ));
    assert!(
        matches!(rx.try_recv(), Ok(UiToDsp::Tune { freq_hz, .. }) if freq_hz.to_bits() == center.to_bits())
    );
    (ctx, rx)
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn manual_tune_clears_the_remembered_vfo_offset() {
    adw::init().expect("GTK display");
    let (ctx, rx) = manual_tune_from_offset(146_520_000, sidebar::source_panel::DEVICE_RTLSDR);
    assert_eq!(ctx.state.last_dispatched_vfo_offset_hz.get(), 25_000.0);
    handle_dsp_message(DspToUi::VfoOffsetChanged(0.0), &ctx);
    assert_eq!(ctx.state.last_dispatched_vfo_offset_hz.get(), 0.0);
    assert_eq!(ctx.freq_selector.frequency(), 146_520_000);
    assert_eq!(ctx.spectrum_handle.vfo_offset_hz(), 0.0);
    assert!(rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn vfo_clamp_updates_the_baseline_without_sending_another_request() {
    adw::init().expect("GTK display");
    let (tune, rx) = receiver();
    let ctx = dispatcher(tune, &sidebar::build_panels());
    ctx.state.dispatch_vfo_offset(60_000.0);
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetVfoOffset(60_000.0))));
    handle_dsp_message(DspToUi::VfoOffsetChanged(37_500.0), &ctx);
    assert_eq!(ctx.state.last_dispatched_vfo_offset_hz.get(), 37_500.0);
    assert_eq!(ctx.spectrum_handle.vfo_offset_hz(), 37_500.0);
    assert!(rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn vfo_older_replies_and_automatic_changes_cannot_consume_a_later_edit() {
    adw::init().expect("GTK display");
    let (tune, rx) = receiver();
    let ctx = dispatcher(tune, &sidebar::build_panels());
    ctx.state.dispatch_vfo_offset(1_000.0);
    ctx.state.dispatch_vfo_offset(60_000.0);
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetVfoOffset(1_000.0))));
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetVfoOffset(60_000.0))));
    handle_dsp_message(DspToUi::VfoOffsetChanged(1_000.0), &ctx);
    handle_dsp_message(DspToUi::VfoOffsetAdjusted(750.0), &ctx);
    assert_eq!(ctx.state.last_dispatched_vfo_offset_hz.get(), 60_000.0);
    assert!(ctx.state.vfo_pending());
    handle_dsp_message(DspToUi::VfoOffsetChanged(37_500.0), &ctx);
    assert_eq!(ctx.state.last_dispatched_vfo_offset_hz.get(), 37_500.0);
    assert!(!ctx.state.vfo_pending());
    handle_dsp_message(DspToUi::VfoOffsetAdjusted(18_750.0), &ctx);
    assert_eq!(ctx.state.last_dispatched_vfo_offset_hz.get(), 18_750.0);
    assert!(rx.try_recv().is_err());
}
