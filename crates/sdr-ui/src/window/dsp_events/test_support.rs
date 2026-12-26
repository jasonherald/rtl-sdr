//! Shared GTK fixtures for the DSP message dispatcher.
use super::*;
use crate::messages::UiToDsp;
use crate::window::{ScannerForceDisable, TuneCtx};
use std::sync::{Arc, mpsc};

pub(super) fn receiver() -> (TuneCtx, mpsc::Receiver<UiToDsp>) {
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
