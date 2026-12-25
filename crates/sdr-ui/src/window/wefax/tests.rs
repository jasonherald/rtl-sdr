use super::*;
use crate::messages::{UiToDsp, WefaxState};
use crate::sidebar::satellites_recorder::Action as RecorderAction;
use crate::window::satellites;
use std::sync::mpsc;

mod scan_once;
mod timetable;

fn receiver() -> (Rc<AppState>, mpsc::Receiver<UiToDsp>) {
    let (tx, rx) = mpsc::channel();
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let state = AppState::new_shared(tx, std::sync::Arc::new(config));
    state.is_running.set(true);
    state.center_frequency.set(14_230_000.0);
    state.demod_mode.set(DemodMode::Usb);
    (state, rx)
}

fn start_scan(state: &AppState) -> SavedTune {
    handoff::enable(state, false, 3_100.0, -1_250.0).expect("can enable");
    let saved = state.wefax_saved_tune.borrow().clone();
    assert!(matches!(
        next_actions(state).as_slice(),
        [Action::ResetDecoder, Action::Tune(_)]
    ));
    saved
}

fn enter_imaging(state: &AppState) {
    state.wefax_present.set(true);
    assert_eq!(next_actions(state), [] as [Action; 0]);
    state.wefax_last_state.set(WefaxState::Imaging);
    assert_eq!(next_actions(state), [Action::OpenViewer]);
    assert!(state.is_recording());
}

fn assert_released(state: &AppState) {
    assert!(!state.wefax_present.get());
    assert_eq!(state.wefax_last_state.get(), WefaxState::Idle);
    assert!(matches!(
        state.wefax_catcher.borrow().state(),
        CatcherState::Idle
    ));
}

#[test]
fn source_stop_clears_a_live_catch_and_releases_its_original_tune_once() {
    let (state, _rx) = receiver();
    let saved = start_scan(&state);
    enter_imaging(&state);

    state.is_running.set(false);
    assert_eq!(handoff::disable(&state), Some(saved));
    assert_released(&state);
    assert!(!state.is_recording());
    assert!(!state.wefax_enabled.get());
    assert_eq!(handoff::disable(&state), None);
    state.is_running.set(true);
    assert_eq!(next_actions(&state), [] as [Action; 0]);
}

#[test]
fn pass_preempts_imaging_without_retuning_and_resumes_a_clean_scan_after_restore() {
    let (state, rx) = receiver();
    let saved = start_scan(&state);
    enter_imaging(&state);
    state.center_frequency.set(4_235_000.0);
    state.demod_mode.set(DemodMode::Wefax);
    assert_eq!(original_tune(&state, WEFAX_TUNE_BANDWIDTH_HZ, 0.0), saved);

    begin_satellite_pass(&state);
    assert_released(&state);
    assert!(state.wefax_enabled.get());
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::ResetWefaxDecoder)));
    for _ in 0..30 {
        assert_eq!(next_actions(&state), [] as [Action; 0]);
    }
    assert!(rx.try_recv().is_err());

    end_satellite_pass(&state, true);
    assert!(matches!(
        next_actions(&state).as_slice(),
        [Action::ResetDecoder, Action::Tune(_)]
    ));
    assert_eq!(next_actions(&state), [] as [Action; 0]);
    assert!(matches!(
        state.wefax_catcher.borrow().state(),
        CatcherState::Scanning { .. }
    ));
    assert_eq!(handoff::disable(&state), Some(saved));
}

#[test]
fn cancelling_a_paused_catch_never_restores_over_the_pass_or_restarts_at_los() {
    let (state, rx) = receiver();
    start_scan(&state);
    begin_satellite_pass(&state);
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::ResetWefaxDecoder)));
    assert_eq!(handoff::disable(&state), None);
    assert!(state.satellite_owns_receiver());
    assert_eq!(next_actions(&state), [] as [Action; 0]);
    end_satellite_pass(&state, true);
    assert!(!state.satellite_owns_receiver());
    assert_eq!(next_actions(&state), [] as [Action; 0]);
    assert!(rx.try_recv().is_err());
}

#[test]
fn pass_before_first_scan_tick_never_tunes_or_resumes_a_stopped_source() {
    for (was_running, still_running) in [(true, false), (false, true)] {
        let (state, rx) = receiver();
        state.wefax_enabled.set(true);
        begin_satellite_pass(&state);
        assert_eq!(next_actions(&state), [] as [Action; 0]);
        state.is_running.set(still_running);
        end_satellite_pass(&state, was_running);
        assert!(!state.wefax_enabled.get());
        assert_eq!(next_actions(&state), [] as [Action; 0]);
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn recording_without_wefax_does_not_reset_or_enable_it() {
    let (state, rx) = receiver();
    begin_satellite_pass(&state);
    assert_eq!(next_actions(&state), [] as [Action; 0]);
    end_satellite_pass(&state, true);
    assert_eq!(next_actions(&state), [] as [Action; 0]);
    assert!(!state.wefax_enabled.get());
    assert!(rx.try_recv().is_err());
}

/// Exercises the real enable switch,
/// signal suppression, dropdown, frequency selector and DSP command order.
#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_wefax_source_stop_and_satellite_handoff() {
    adw::init().expect("GTK display");
    check_manual_wefax_controls();
    let (state, rx) = receiver();
    let panels = crate::sidebar::build_panels();
    let handles = &panels.wefax.handles;
    let overlay = adw::ToastOverlay::new();
    let (deps, mode) = widget_deps(&state, &panels, &overlay);
    connect_wefax_panel(&panels, &state, &deps.tune, &overlay);
    tune_to_target(
        &deps.tune,
        14_230_000,
        DemodMode::Usb,
        3_100.0,
        "test setup",
    );
    deps.tune.spectrum_handle.set_vfo_offset(-1_250.0);

    handles.enable_switch.set_active(true);
    tick_once(&state, &deps);
    assert_eq!(mode.get(), DemodMode::Wefax);
    assert_ne!(deps.tune.freq_selector.frequency(), 14_230_000);
    enter_imaging(&state);
    exercise_satellite_tune(&deps, handles, &rx);
    assert_eq!(mode.get(), DemodMode::Wefax);
    let _ = rx.try_iter().count();
    check_restart_after_wefax_restore(&deps, handles, &rx, &mode);
}

fn check_restart_after_wefax_restore(
    deps: &WefaxDeps,
    handles: &WefaxPanelHandles,
    rx: &mpsc::Receiver<UiToDsp>,
    mode: &std::cell::Cell<DemodMode>,
) {
    let state = &deps.tune.state;
    let header = crate::window::layout::build_header_bar(&gtk4::ToggleButton::new(), state);
    header.play_button.set_active(true);
    header.play_button.set_active(false);
    header.play_button.set_active(true);
    assert!(state.stop_pending() && !state.is_running.get());
    on_source_stopped(&deps.tune);
    state.finish_source_stop();
    assert!(header.play_button.is_active() && state.is_running.get());
    tick_once(state, deps);
    assert!(!handles.enable_switch.is_active());
    assert_eq!(handles.status_label.text(), "Idle");
    assert_eq!(mode.get(), DemodMode::Usb);
    assert_eq!(deps.tune.freq_selector.frequency(), 14_230_000);
    assert!(matches!(
        rx.try_iter().collect::<Vec<_>>().as_slice(),
        [
            UiToDsp::Stop,
            UiToDsp::Tune {
                freq_hz: 14_230_000.0,
                ..
            },
            UiToDsp::SetDemodMode(DemodMode::Usb),
            UiToDsp::SetBandwidth(3_100.0),
            UiToDsp::SetVfoOffset(-1_250.0),
            UiToDsp::Start,
        ]
    ));
}

fn check_manual_wefax_controls() {
    use crate::state::SatelliteHandoff;
    use crate::window::{connect_scanner_panel, connect_source_panel};
    let (state, rx) = receiver();
    let panels = crate::sidebar::build_panels();
    let overlay = adw::ToastOverlay::new();
    let (deps, _) = widget_deps(&state, &panels, &overlay);
    connect_scanner_panel(
        &panels,
        &state,
        &state.config,
        &deps.tune.spectrum_handle,
        &overlay,
    );
    connect_source_panel(
        &panels,
        &state,
        &overlay,
        Rc::default(),
        &state.config,
        &Rc::default(),
    );
    crate::window::dsp_events::apply_converter_offset(
        &state,
        &panels.source.converter_offset_row,
        0.0,
        0.0,
    );
    let _ = rx.try_iter().count();
    state.demod_mode.set(DemodMode::Wefax);
    state
        .satellite_handoff
        .replace(SatelliteHandoff::Waiting(Vec::new()));
    assert!(!state.wefax_enabled.get());
    panels.scanner.master_switch.set_active(true);
    assert!(!panels.scanner.master_switch.is_active());
    assert!(
        !rx.try_iter()
            .any(|cmd| matches!(cmd, UiToDsp::SetScannerEnabled(true)))
    );
    check_source_switch_on_stop(&state, &panels.source, &rx);
}

fn check_reserved_tuner_settings(
    state: &AppState,
    source: &crate::sidebar::SourcePanel,
    rx: &mpsc::Receiver<UiToDsp>,
) {
    use crate::sidebar::source_panel as settings;
    source
        .direct_sampling_row
        .set_selected(settings::DIRECT_SAMPLING_Q_BRANCH_IDX);
    source.offset_tuning_row.set_active(true);
    assert_eq!(
        source.direct_sampling_row.selected(),
        settings::DIRECT_SAMPLING_DISABLED_IDX
    );
    assert!(!source.offset_tuning_row.is_active());
    assert_eq!(
        settings::load_source_rtl_direct_sampling_mode(&state.config),
        settings::DIRECT_SAMPLING_DISABLED_IDX
    );
    assert!(!settings::load_source_rtl_offset_tuning(&state.config));
    assert!(rx.try_recv().is_err());
}

fn check_source_switch_on_stop(
    state: &AppState,
    source: &crate::sidebar::SourcePanel,
    rx: &mpsc::Receiver<UiToDsp>,
) {
    let row = &source.device_row;
    let converter = &source.converter_offset_row;
    let initial_offset = converter.value();
    let original = row.selected();
    let file = crate::sidebar::source_panel::DEVICE_FILE;
    assert_ne!(original, file);
    for phase in [
        crate::state::SatelliteHandoff::Waiting(Vec::new()),
        crate::state::SatelliteHandoff::Active,
    ] {
        state.satellite_handoff.replace(phase);
        check_reserved_tuner_settings(state, source, rx);
        row.set_selected(file);
        converter.set_value(-20.0);
        assert_eq!(row.selected(), original);
        assert_eq!(converter.value(), initial_offset);
        assert_eq!(
            crate::sidebar::source_panel::load_source_converter_offset_hz(&state.config),
            0.0
        );
        assert!(!rx.try_iter().any(|cmd| matches!(
            cmd,
            UiToDsp::SetSourceType { .. } | UiToDsp::SetConverterOffset(_)
        )));
    }
    state.is_running.set(false);
    crate::window::satellites::interrupt_on_stop(state, None);
    source.direct_sampling_row.set_selected(2);
    source.offset_tuning_row.set_active(true);
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetDirectSampling(2))));
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetOffsetTuning(true))));
    converter.set_value(1.0);
    assert!(
        rx.try_iter()
            .any(|cmd| matches!(cmd, UiToDsp::SetConverterOffset(1_000_000.0)))
    );
    check_converter_confirmation(state, converter, rx);
    row.set_selected(file);
    assert_eq!(row.selected(), file);
    assert!(
        rx.try_iter()
            .any(|cmd| matches!(cmd, UiToDsp::SetSourceType { .. }))
    );
}

fn check_converter_confirmation(
    state: &AppState,
    row: &adw::SpinRow,
    rx: &mpsc::Receiver<UiToDsp>,
) {
    use crate::sidebar::source_panel::load_source_converter_offset_hz;
    use crate::window::dsp_events::apply_converter_offset;
    assert_eq!(load_source_converter_offset_hz(&state.config), 0.0);
    apply_converter_offset(state, row, 1_000_000.0, 1_000_000.0);
    assert_eq!(load_source_converter_offset_hz(&state.config), 1_000_000.0);
    row.set_value(-20.0);
    row.set_value(-30.0);
    let _ = rx.try_iter().count();
    apply_converter_offset(state, row, -20_000_000.0, 1_000_000.0);
    assert_eq!(row.value(), -30.0, "a newer edit is pending");
    apply_converter_offset(state, row, -30_000_000.0, 1_000_000.0);
    assert_eq!(row.value(), 1.0);
    assert_eq!(load_source_converter_offset_hz(&state.config), 1_000_000.0);
    row.set_value(-20.0);
    row.set_value(0.0);
    row.set_value(-20.0);
    let _ = rx.try_iter().count();
    apply_converter_offset(state, row, -20_000_000.0, 1_000_000.0);
    assert_eq!(row.value(), -20.0, "the repeated edit is still pending");
    apply_converter_offset(state, row, 0.0, 0.0);
    apply_converter_offset(state, row, -20_000_000.0, -20_000_000.0);
    assert_eq!(state.converter_edits_pending.get(), 0);
    assert_eq!(row.value(), -20.0);
    assert_eq!(
        load_source_converter_offset_hz(&state.config),
        -20_000_000.0
    );
    assert!(
        rx.try_recv().is_err(),
        "rollback must not trigger another tune"
    );
}

fn exercise_satellite_tune(
    deps: &WefaxDeps,
    handles: &WefaxPanelHandles,
    rx: &mpsc::Receiver<UiToDsp>,
) {
    let state = &deps.tune.state;
    let tune = super::super::build_tune_to_satellite(&deps.tune);
    let _ = rx.try_iter().count();
    let interpret = confirm_satellite_tune(state, &tune, rx);
    assert!(matches!(
        rx.try_iter().collect::<Vec<_>>().as_slice(),
        [
            UiToDsp::SetDemodMode(DemodMode::Lrpt),
            UiToDsp::SetBandwidth(144_000.0),
        ]
    ));
    assert_eq!(handles.status_label.text(), "Paused — satellite recording");
    assert!(!handles.stations_group.is_sensitive());
    assert!(handles.enable_switch.is_sensitive());
    tick_once(state, deps);
    tune_and_camp(deps, "NMF Boston", 4_235_000);
    assert!(rx.try_recv().is_err());
    assert_eq!(deps.tune.freq_selector.frequency(), 137_900_000);

    tune(14_230_000, DemodMode::Usb, 3_100);
    assert!(rx.try_recv().is_err());
    assert_eq!(deps.tune.freq_selector.frequency(), 137_900_000);
    check_satellite_return(deps, rx, &*interpret);
    tick_once(state, deps);
    assert!(handles.stations_group.is_sensitive());
    assert!(handles.status_label.text().starts_with("Scanning"));
}

fn check_satellite_return(
    deps: &WefaxDeps,
    rx: &mpsc::Receiver<UiToDsp>,
    interpret: &dyn Fn(RecorderAction),
) {
    let state = &deps.tune.state;
    let saved = crate::sidebar::satellites_recorder::SavedTune {
        freq_hz: 14_230_000.0,
        mode: DemodMode::Usb,
        bandwidth_hz: 3_100,
        ..crate::sidebar::satellites_recorder::default_tune()
    };
    interpret(RecorderAction::RestoreTune(saved));
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::RestoreSatelliteTune(14_230_000.0))
    ));
    tick_once(state, deps);
    assert!(rx.try_recv().is_err());
    satellites::finish_restore(state);
    assert_eq!(deps.tune.freq_selector.frequency(), 14_230_000);
    assert!(matches!(
        rx.try_iter().collect::<Vec<_>>().as_slice(),
        [
            UiToDsp::SetDemodMode(DemodMode::Usb),
            UiToDsp::SetBandwidth(3_100.0),
        ]
    ));
}

fn widget_recorder_interpreter(
    state: &Rc<AppState>,
    tune: &Rc<super::super::TuneFn>,
) -> Rc<dyn Fn(RecorderAction)> {
    let interpret: Rc<dyn Fn(RecorderAction)> = {
        let state = Rc::clone(state);
        let tune = Rc::clone(tune);
        Rc::new(move |action| match action {
            RecorderAction::StartAutoRecord {
                freq_hz,
                mode,
                bandwidth_hz,
                ..
            } => {
                begin_satellite_pass(&state);
                tune(freq_hz, mode, bandwidth_hz);
            }
            RecorderAction::RestoreTune(saved) => {
                satellites::restore_pass(&state, saved, |target| {
                    assert_eq!(target.freq_hz, 14_230_000.0);
                    tune(14_230_000, target.mode, target.bandwidth_hz);
                });
            }
            _ => unreachable!("unexpected recorder action"),
        })
    };
    state
        .recorder_action_interpreter
        .replace(Some(Rc::downgrade(&interpret)));
    interpret
}

fn confirm_satellite_tune(
    state: &Rc<AppState>,
    tune: &Rc<super::super::TuneFn>,
    rx: &mpsc::Receiver<UiToDsp>,
) -> Rc<dyn Fn(RecorderAction)> {
    let interpret = widget_recorder_interpreter(state, tune);
    let start = RecorderAction::StartAutoRecord {
        satellite: "METEOR-M2 4".into(),
        norad_id: sdr_sat::METEOR_M2_4_NORAD_ID,
        freq_hz: 137_900_000,
        mode: DemodMode::Lrpt,
        bandwidth_hz: 144_000,
        protocol: sdr_sat::ImagingProtocol::Lrpt,
    };
    satellites::dispatch_start(state, vec![start], &*interpret);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::TrySatelliteTune(137_900_000.0))
    ));
    let previous = state.center_frequency.get();
    tune(137_100_000, DemodMode::Nfm, 38_000);
    assert_eq!(state.center_frequency.get(), previous);
    assert!(rx.try_recv().is_err());
    assert_eq!(state.demod_mode.get(), DemodMode::Wefax);
    satellites::finish_wefax_handoff(state, Ok(())).expect("confirmed tune");
    interpret
}

fn widget_deps(
    state: &Rc<AppState>,
    panels: &SidebarPanels,
    overlay: &adw::ToastOverlay,
) -> (WefaxDeps, Rc<std::cell::Cell<DemodMode>>) {
    let (demod_dropdown, mode) = crate::header::build_demod_selector();
    let tx = state.ui_tx.clone();
    demod_dropdown.connect_selected_notify(move |dd| {
        if let Some(selected) = crate::header::demod_selector::index_to_demod_mode(dd.selected()) {
            tx.send(UiToDsp::SetDemodMode(selected)).expect("receiver");
        }
    });
    let (_, spectrum) = crate::spectrum::build_spectrum_view(state.ui_tx.clone());
    let tune = TuneCtx {
        state: Rc::clone(state),
        freq_selector: crate::header::build_frequency_selector(),
        demod_dropdown,
        spectrum_handle: Rc::new(spectrum),
        scanner_force_disable: Rc::new(super::super::ScannerForceDisable {
            master_switch: panels.scanner.master_switch.downgrade(),
            toast_overlay: overlay.downgrade(),
        }),
        bandwidth_row: panels.radio.bandwidth_row.clone(),
        radio_panel: panels.radio.clone(),
        status_bar: Rc::new(crate::status_bar::build_status_bar()),
    };
    let deps = WefaxDeps {
        tune,
        parent_provider: Rc::new(|| None),
        toast_overlay: overlay.downgrade(),
    };
    (deps, mode)
}

#[test]
fn enable_refuses_conflicts_and_repeated_pass_edges_are_idempotent() {
    let (state, rx) = receiver();
    assert!(handoff::enable(&state, true, 3_100.0, -800.0).is_err());
    assert!(!state.wefax_enabled.get());
    end_satellite_pass(&state, false);
    handoff::enable(&state, false, 3_100.0, -800.0).expect("receiver available");
    assert!(matches!(
        next_actions(&state).as_slice(),
        [Action::ResetDecoder, Action::Tune(_)]
    ));
    begin_satellite_pass(&state);
    begin_satellite_pass(&state);
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::ResetWefaxDecoder)));
    assert!(rx.try_recv().is_err());
    assert!(handoff::enable(&state, false, 2_400.0, 0.0).is_err());
    end_satellite_pass(&state, true);
    end_satellite_pass(&state, false);
    assert!(state.wefax_enabled.get());
    assert!(matches!(
        next_actions(&state).as_slice(),
        [Action::ResetDecoder, Action::Tune(_)]
    ));
    assert!(matches!(
        handoff::disable(&state),
        Some(SavedTune {
            bandwidth_hz: 3_100.0,
            vfo_offset_hz: -800.0,
            ..
        })
    ));
}

#[test]
fn handoff_ignores_stale_live_updates_but_still_delivers_complete_charts() {
    use crate::messages::DspToUi;
    let (state, _rx) = receiver();
    let updates = [
        DspToUi::WefaxState(WefaxState::Imaging),
        DspToUi::WefaxPresence(true),
        DspToUi::WefaxLineDecoded(23),
    ];
    assert!(updates.iter().all(|event| !stale_update(&state, event)));
    begin_satellite_pass(&state);
    assert!(updates.iter().all(|event| stale_update(&state, event)));
    let image = state.wefax_image.handle();
    image.write_line(0, 3, &[55, 13, 23]);
    let complete = DspToUi::WefaxImageComplete(image.take_completed().expect("one decoded row"));
    assert!(!stale_update(&state, &complete));
    end_satellite_pass(&state, true);
    assert!(updates.iter().all(|event| !stale_update(&state, event)));
}
