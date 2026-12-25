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

fn scan_before_manual_reply(
    ctx: &TuneCtx,
    rx: &mpsc::Receiver<UiToDsp>,
) -> (gtk4::Button, u64, u64) {
    let panels = sidebar::build_panels();
    let overlay = adw::ToastOverlay::new();
    wefax::connect_wefax_panel(&panels, &ctx.state, ctx, &overlay);
    save_source_device_index(&ctx.state.config, DEVICE_AIRSPY);
    ctx.state.is_running.set(true);
    let manual = manual_request(ctx, rx, 107_000_000);
    let button = &panels.wefax.handles.scan_now;
    button.emit_clicked();
    let Ok(UiToDsp::TryWefaxTune { id, .. }) = rx.try_recv() else {
        unreachable!("expected first scan tune");
    };
    (button.clone(), manual, id)
}

fn take_tunes(rx: &mpsc::Receiver<UiToDsp>) -> Vec<f64> {
    rx.try_iter()
        .filter_map(|msg| match msg {
            UiToDsp::Tune { freq_hz, .. } => Some(freq_hz),
            _ => None,
        })
        .collect()
}

fn override_tune(ctx: &TuneCtx, hz: f64) -> u64 {
    assert!(crate::window::apply_manual_tune(
        hz,
        "manual override",
        &ctx.state,
        &ctx.scanner_force_disable,
        &ctx.status_bar,
        &ctx.spectrum_handle,
        &ctx.radio_panel,
    ));
    ctx.state.airspy_request.get().unwrap().id
}

#[test]
fn airspy_acceptance_clears_only_the_matching_request() {
    let (tx, _rx) = mpsc::channel();
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let state = AppState::new_shared(tx, Arc::new(config));
    save_source_device_index(&state.config, DEVICE_AIRSPY);
    state.dispatch_tune(107_000_000.0);
    let first = state.airspy_request.get().unwrap();
    state.dispatch_tune(107_000_000.0);
    state.note_vfo_request(-250.0);
    let retry = state.airspy_request.get().unwrap();
    on_airspy_tune_accepted(&state, first.id);
    assert_eq!(state.airspy_request.get(), Some(retry));
    on_airspy_tune_accepted(&state, retry.id);
    assert_eq!(state.airspy_request.get(), None);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn cancel_scan_before_airspy_rejection_restores_only_the_confirmed_tune() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
    on_airspy_tune_accepted(&ctx.state, manual - 1);
    button.emit_clicked();
    assert!(!button.is_sensitive());
    assert!(rx.try_recv().is_err());
    on_airspy_tune_rejected(&ctx, manual, 107_000_000.0, 100_000_000.0, 500.0);
    // The successful scan zeroed the previous VFO before its reply.
    on_vfo_offset_changed(&ctx, 0.0);
    wefax::finish_tune(&ctx, scan, Ok(())).expect("first channel accepted");
    let commands = rx.try_iter().collect::<Vec<_>>();
    assert!(
        matches!(
            commands.as_slice(),
            [
                UiToDsp::ResetWefaxDecoder,
                UiToDsp::Tune {
                    freq_hz: 100_000_000.0,
                    ..
                },
                UiToDsp::SetBandwidth(_),
                UiToDsp::SetVfoOffset(500.0),
            ]
        ),
        "{commands:?}"
    );
    assert!(!ctx.state.wefax_enabled.get());
    on_vfo_offset_changed(&ctx, 500.0);
    assert_display(&ctx, 100_000_000.0, 500.0, 100_000_500);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn cancelled_airspy_scan_never_retunes_if_the_first_channel_was_refused() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
    button.emit_clicked();
    on_airspy_tune_rejected(&ctx, manual, 107_000_000.0, 100_000_000.0, 500.0);
    assert!(wefax::finish_tune(&ctx, scan, Err("busy".into())).is_err());
    assert!(rx.try_recv().is_err());
    assert!(!ctx.state.wefax_enabled.get());
    assert!(button.is_sensitive());
    assert_display(&ctx, 100_000_000.0, 500.0, 100_000_500);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn cancel_scan_restores_an_accepted_airspy_tune_once_and_immediately_if_confirmed() {
    adw::init().expect("GTK display");
    for confirmed in [true, false] {
        let (ctx, rx) = receiver();
        let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
        if confirmed {
            on_airspy_tune_accepted(&ctx.state, manual);
        }
        button.emit_clicked();
        assert_eq!(ctx.state.wefax_enabled.get(), !confirmed);
        if !confirmed {
            assert!(rx.try_recv().is_err());
            on_airspy_tune_accepted(&ctx.state, manual);
            wefax::finish_tune(&ctx, scan - 1, Ok(())).unwrap();
            assert!(rx.try_recv().is_err(), "stale scan reply");
            wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
        }
        assert_eq!(take_tunes(&rx), [107_000_000.0]);
        assert!(!ctx.state.wefax_enabled.get());
        assert!(button.is_sensitive());
        wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
        assert!(rx.try_recv().is_err(), "already restored");
    }
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn pending_airspy_cancellation_yields_to_a_confirmed_manual_tune() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
    button.emit_clicked();
    let replacement = override_tune(&ctx, 108_000_000.0);
    on_airspy_tune_rejected(&ctx, manual, 107_000_000.0, 100_000_000.0, 500.0);
    wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
    let latest = override_tune(&ctx, 109_000_000.0);
    on_airspy_tune_accepted(&ctx.state, replacement);
    assert_eq!(ctx.state.airspy_request.get().unwrap().id, latest);
    on_airspy_tune_rejected(&ctx, latest, 109_000_000.0, 108_000_000.0, 0.0);
    assert_eq!(take_tunes(&rx), [108_000_000.0, 109_000_000.0]);
    assert_eq!(ctx.state.center_frequency.get(), 108_000_000.0);
    assert!(!ctx.state.wefax_enabled.get());
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn failed_manual_override_cannot_strand_the_receiver_on_a_scan_channel() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
    button.emit_clicked();
    let replacement = override_tune(&ctx, 108_000_000.0);
    ctx.state.note_vfo_request(-250.0);
    on_airspy_tune_accepted(&ctx.state, manual);
    wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
    assert!(ctx.state.recorder_waiting());
    assert_eq!(take_tunes(&rx), [108_000_000.0]);
    on_airspy_tune_accepted(&ctx.state, manual);
    on_airspy_tune_rejected(&ctx, replacement, 108_000_000.0, 4_235_000.0, 0.0);
    assert_eq!(take_tunes(&rx), [107_000_000.0]);
    assert_display(&ctx, 107_000_000.0, 0.0, 107_000_000);
    assert!(!ctx.state.recorder_waiting());
    assert!(!ctx.state.wefax_enabled.get());
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn satellite_snapshot_waits_for_the_airspy_replacement_to_commit() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
    button.emit_clicked();
    let replacement = override_tune(&ctx, 108_000_000.0);
    assert!(ctx.state.recorder_waiting());
    on_airspy_tune_accepted(&ctx.state, manual);
    wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
    assert!(ctx.state.recorder_waiting());
    on_airspy_tune_accepted(&ctx.state, replacement);
    assert!(!ctx.state.recorder_waiting());
    let snapshot = wefax::original_tune(&ctx.state, 3_100.0, ctx.spectrum_handle.vfo_offset_hz());
    assert_eq!(snapshot.center_hz, 108_000_000.0);
    assert_eq!(take_tunes(&rx), [108_000_000.0]);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn spectrum_gesture_after_cancel_follows_the_confirmed_airspy_center() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
    button.emit_clicked();
    ctx.state.note_vfo_request(750.0);
    on_airspy_tune_accepted(&ctx.state, manual);
    wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
    assert_eq!(ctx.spectrum_handle.vfo_offset_hz(), 750.0);
    assert!(
        rx.try_iter()
            .any(|msg| matches!(msg, UiToDsp::SetVfoOffset(750.0)))
    );
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn pending_airspy_cancellation_yields_to_a_satellite_handoff() {
    use crate::state::SatelliteHandoff;
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
    button.emit_clicked();
    ctx.state
        .satellite_handoff
        .replace(SatelliteHandoff::Waiting(Vec::new()));
    on_airspy_tune_rejected(&ctx, manual, 107_000_000.0, 100_000_000.0, 500.0);
    wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
    assert!(rx.try_recv().is_err(), "no competing restore");
    ctx.state
        .satellite_handoff
        .replace(SatelliteHandoff::Confirmed);
    wefax::begin_satellite_pass(&ctx.state);
    assert!(!ctx.state.wefax_enabled.get());
    assert!(ctx.state.satellite_owns_receiver());
    assert!(rx.try_recv().is_err());
}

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
    ctx.state
        .send_dsp(UiToDsp::SetSourceType(crate::messages::SourceType::RtlSdr));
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
