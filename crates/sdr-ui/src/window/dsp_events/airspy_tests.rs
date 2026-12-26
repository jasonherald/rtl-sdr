use super::*;
use crate::messages::UiToDsp;
use crate::sidebar::source_panel::{DEVICE_AIRSPY, DEVICE_RTLSDR, save_source_device_index};
use crate::window::wefax;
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

fn manual_request(ctx: &TuneCtx, rx: &mpsc::Receiver<UiToDsp>, hz: u32) -> u64 {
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
}

fn assert_display(ctx: &TuneCtx, center: f64, offset: f64, dial: u64) {
    assert_eq!(ctx.state.center_frequency.get(), center);
    assert_eq!(ctx.spectrum_handle.center_frequency(), center);
    assert_eq!(ctx.spectrum_handle.vfo_offset_hz(), offset);
    assert_eq!(ctx.freq_selector.frequency(), dial);
}

mod gain;
mod scan_cancel;

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn airspy_rejection_follows_the_latest_tune_across_a_source_switch() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    save_source_device_index(&ctx.state.config, DEVICE_AIRSPY);
    let request = |hz| manual_request(&ctx, &rx, hz);
    let first = request(107_000_000);
    request(108_000_000);
    let retry = request(107_000_000);
    assert_ne!(first, retry);
    let reject = |id| on_airspy_tune_rejected(&ctx, id, 107_000_000.0, 100_000_000.0, 500.0);
    reject(first);
    assert_display(&ctx, 107_000_000.0, 0.0, 107_000_000);
    // A receiver switch inherits the controller center until a newer tune.
    save_source_device_index(&ctx.state.config, DEVICE_RTLSDR);
    ctx.state.send_dsp(UiToDsp::SetSourceType {
        source_type: crate::messages::SourceType::RtlSdr,
        id: crate::messages::SourceSelectionId(1),
    });
    reject(retry);
    assert_display(&ctx, 100_000_000.0, 500.0, 100_000_500);
    let rtl = request(107_000_000);
    reject(retry);
    reject(rtl);
    assert_display(&ctx, 107_000_000.0, 0.0, 107_000_000);
}

fn request_scan(state: &AppState) -> u64 {
    use crate::sidebar::wefax_catcher::{Action, StationChoice, TickCtx};
    let mut catcher = state.wefax_catcher.borrow_mut();
    catcher.scan_once();
    let actions = catcher.tick(TickCtx {
        enabled: true,
        choice: StationChoice::Auto,
        user_lat: 30.0,
        user_lon: -90.0,
        now_min: 0,
        wefax_state: crate::messages::WefaxState::Idle,
        fax_present: false,
        saved_tune: state.wefax_saved_tune.borrow().clone(),
    });
    let [Action::ResetDecoder, Action::Tune(freq_hz)] = actions.as_slice() else {
        unreachable!("initial scan dwell");
    };
    let id = catcher.begin_live_tune();
    state.send_dsp(UiToDsp::TryWefaxTune {
        id,
        freq_hz: *freq_hz,
    });
    id
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn failed_handoffs_leave_the_dsp_tune_visible_after_a_manual_rejection() {
    use crate::messages::SatelliteTuneError;
    use crate::sidebar::satellites_recorder::Action;
    use crate::window::satellites;
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let state = &ctx.state;
    save_source_device_index(&state.config, DEVICE_AIRSPY);
    state.is_running.set(true);
    let reject = |id| on_airspy_tune_rejected(&ctx, id, 107_000_000.0, 100_000_000.0, 500.0);

    let first = manual_request(&ctx, &rx, 107_000_000);
    state.wefax_enabled.set(true);
    let scan = request_scan(state);
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::TryWefaxTune { .. })));
    reject(first);
    assert!(wefax::finish_tune(&ctx, scan, Err("busy".into())).is_err());
    assert_display(&ctx, 100_000_000.0, 500.0, 100_000_500);

    let second = manual_request(&ctx, &rx, 107_000_000);
    state.demod_mode.set(sdr_types::DemodMode::Wefax);
    let action = Action::StartAutoRecord {
        satellite: "METEOR-M2 4".into(),
        norad_id: sdr_sat::METEOR_M2_4_NORAD_ID,
        freq_hz: 137_900_000,
        mode: sdr_types::DemodMode::Lrpt,
        bandwidth_hz: 144_000,
        protocol: sdr_sat::ImagingProtocol::Lrpt,
    };
    satellites::dispatch_start(state, vec![action], &|_| unreachable!("no confirmation"));
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::TrySatelliteTune(_))));
    reject(second);
    assert!(satellites::finish_wefax_handoff(state, Err(SatelliteTuneError::Locked)).is_err());
    assert_display(&ctx, 100_000_000.0, 500.0, 100_000_500);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn confirmed_scan_restores_the_corrected_pre_scan_tune() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let state = &ctx.state;
    save_source_device_index(&state.config, DEVICE_AIRSPY);
    state.is_running.set(true);
    let request = manual_request(&ctx, &rx, 107_000_000);
    *state.wefax_saved_tune.borrow_mut() = wefax::original_tune(state, 3_100.0, 0.0);
    state.wefax_enabled.set(true);
    let scan = request_scan(state);
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::TryWefaxTune { .. })));
    on_airspy_tune_rejected(&ctx, request, 107_000_000.0, 100_000_000.0, 500.0);
    let original = wefax::original_tune(state, 0.0, 0.0);
    assert_eq!(original.center_hz, 100_000_000.0);
    assert_eq!(original.vfo_offset_hz, 500.0);
    assert_eq!(original.bandwidth_hz, 3_100.0);
    wefax::finish_tune(&ctx, scan, Ok(())).expect("accepted scan");
    let _ = rx.try_iter().count();
    wefax::on_source_stopped(&ctx);
    assert!(rx.try_iter().any(|msg| matches!(
        msg,
        UiToDsp::Tune {
            freq_hz: 100_000_000.0,
            ..
        }
    )));
    assert_eq!(state.last_dispatched_vfo_offset_hz.get(), 500.0);
}

#[test]
fn recorder_corrects_its_return_tune_only_for_the_snapshotted_request() {
    use crate::sidebar::satellites_recorder::{
        AutoRecorder, SavedTune, State, default_tune, synthetic_meteor_m2_3, test_time,
    };
    let mut recorder = AutoRecorder::new();
    let now = test_time();
    let pass = synthetic_meteor_m2_3(now, 0, 600, 75.0);
    let saved = SavedTune {
        airspy_request: Some(crate::state::AirspyRequest {
            id: 3,
            later_vfo_hz: Some(-250.0),
        }),
        freq_hz: 107_000_000.0,
        ..default_tune()
    };
    recorder.tick(now, &[pass], true, false, 25.0, saved);
    recorder.reject_airspy_tune(1, 97_000_000.0, -100.0);
    assert!(matches!(
        recorder.state(),
        State::BeforePass {
            saved_tune: SavedTune {
                freq_hz: 107_000_000.0,
                ..
            },
            ..
        }
    ));
    recorder.reject_airspy_tune(3, 100_000_000.0, 500.0);
    assert!(matches!(
        recorder.state(),
        State::BeforePass {
            saved_tune: SavedTune {
                freq_hz: 100_000_000.0,
                vfo_offset_hz: -250.0,
                ..
            },
            ..
        }
    ));
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn later_vfo_edits_belong_to_the_display_and_the_snapshot_that_observed_them() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let state = &ctx.state;
    save_source_device_index(&state.config, DEVICE_AIRSPY);
    let request = manual_request(&ctx, &rx, 107_000_000);
    // The click happened after the center request but before Scan Now.
    state.note_vfo_request(-250.0);
    *state.wefax_saved_tune.borrow_mut() = wefax::original_tune(state, 3_100.0, -250.0);
    state.wefax_enabled.set(true);
    request_scan(state);
    // An explicit reset after acquisition changes only the live overlay.
    state.dispatch_vfo_offset(0.0);
    on_airspy_tune_rejected(&ctx, request, 107_000_000.0, 100_000_000.0, 500.0);
    assert_display(&ctx, 100_000_000.0, 0.0, 100_000_000);
    let saved = state.wefax_catcher.borrow_mut().release_tune().unwrap();
    assert_eq!(saved.center_hz, 100_000_000.0);
    assert_eq!(saved.vfo_offset_hz, -250.0);
    assert_eq!(state.wefax_saved_tune.borrow().vfo_offset_hz, -250.0);
}

fn rate_dispatcher(tune: TuneCtx, panels: &sidebar::SidebarPanels) -> DspEventCtx {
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

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn airspy_dispatcher_routes_discovery_and_live_rate_results() {
    adw::init().unwrap();
    let (tune, rx) = receiver();
    let panels = sidebar::build_panels();
    save_source_device_index(&tune.state.config, DEVICE_AIRSPY);
    crate::window::connect_source_panel(
        &panels,
        &tune.state,
        &adw::ToastOverlay::new(),
        Rc::default(),
        &tune.state.config,
        &Rc::default(),
    );
    let ctx = rate_dispatcher(tune, &panels);
    let source_id = ctx.state.source_id.get();
    let _ = rx.try_iter().count();
    handle_dsp_message(
        DspToUi::SampleRateList {
            source_id,
            rates: vec![6_000_000.0, 3_000_000.0],
            current_hz: 3_000_000.0,
        },
        &ctx,
    );
    assert_eq!(ctx.sample_rate_row.selected(), 1);
    assert!(rx.try_recv().is_err());
    ctx.sample_rate_row.set_selected(0);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetSampleRate {
            rate_hz: 6_000_000.0,
            id: crate::messages::RateEditId(1)
        })
    ));
    handle_dsp_message(
        DspToUi::AirspyRateResult {
            source_id,
            id: crate::messages::RateEditId(1),
            accepted: false,
            current_hz: 3_000_000.0,
        },
        &ctx,
    );
    assert_eq!(ctx.sample_rate_row.selected(), 1);
    assert_eq!(ctx.state.rates.pending_hz.get(), None);
    assert!(rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn airspy_loss_belongs_to_the_active_selection_and_completion_clears_the_switch() {
    use crate::messages::{IqLoss, IqRecordingSummary, SourceSelectionId};
    adw::init().unwrap();
    let (tune, _rx) = receiver();
    let panels = sidebar::build_panels();
    let ctx = rate_dispatcher(tune, &panels);
    let source_id = SourceSelectionId(9);
    ctx.state.source_id.set(source_id);
    let lost = IqLoss {
        driver: 123,
        bridge: 7,
    };
    handle_dsp_message(DspToUi::IqLossChanged { source_id, lost }, &ctx);
    assert!(
        ctx.record_iq_row
            .subtitle()
            .unwrap()
            .contains("driver 123, queue 7")
    );
    ctx.record_iq_row.set_active(true);
    ctx.state.iq_recording_active.set(true);
    handle_dsp_message(
        DspToUi::IqRecordingStopped(IqRecordingSummary {
            lost,
            write_error: None,
        }),
        &ctx,
    );
    assert!(!ctx.record_iq_row.is_active());
    assert!(!ctx.state.iq_recording_active.get());
    ctx.state.source_id.set(SourceSelectionId(10));
    handle_dsp_message(
        DspToUi::IqLossChanged {
            source_id: SourceSelectionId(10),
            lost: IqLoss::default(),
        },
        &ctx,
    );
    handle_dsp_message(DspToUi::IqLossChanged { source_id, lost }, &ctx);
    assert_eq!(
        ctx.record_iq_row.subtitle().unwrap(),
        "Raw IQ samples to WAV"
    );
}
