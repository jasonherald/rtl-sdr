use super::*;
use crate::messages::{UiToDsp, WefaxState};
use std::sync::mpsc;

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
    let saved = original_tune(state, 3_100.0, -1_250.0);
    *state.wefax_saved_tune.borrow_mut() = saved.clone();
    state.wefax_enabled.set(true);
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
    assert!(state.satellite_pass_active.get());
    assert_eq!(next_actions(&state), [] as [Action; 0]);
    end_satellite_pass(&state, true);
    assert!(!state.satellite_pass_active.get());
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

/// Run separately on a GTK display. Exercises the real enable switch,
/// signal suppression, dropdown, frequency selector and DSP command order.
#[test]
#[ignore = "requires a GTK display (can use gtk4-broadwayd)"]
fn gtk_wefax_source_stop_and_satellite_handoff() {
    adw::init().expect("GTK display");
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
    state.is_running.set(false);
    on_source_stopped(&deps.tune);
    tick_once(&state, &deps);
    assert!(!handles.enable_switch.is_active());
    assert_eq!(handles.status_label.text(), "Idle");
    assert_eq!(mode.get(), DemodMode::Usb);
    assert_eq!(deps.tune.freq_selector.frequency(), 14_230_000);
    assert!(matches!(
        rx.try_iter().collect::<Vec<_>>().as_slice(),
        [
            UiToDsp::Tune(14_230_000.0),
            UiToDsp::SetDemodMode(DemodMode::Usb),
            UiToDsp::SetBandwidth(3_100.0),
            UiToDsp::SetVfoOffset(-1_250.0),
        ]
    ));
}

fn exercise_satellite_tune(
    deps: &WefaxDeps,
    handles: &WefaxPanelHandles,
    rx: &mpsc::Receiver<UiToDsp>,
) {
    let state = &deps.tune.state;
    let tune = super::super::build_tune_to_satellite(&deps.tune);
    let _ = rx.try_iter().count();
    begin_satellite_pass(state);
    tune(137_900_000, DemodMode::Lrpt, 144_000);
    assert!(matches!(
        rx.try_iter().collect::<Vec<_>>().as_slice(),
        [
            UiToDsp::ResetWefaxDecoder,
            UiToDsp::Tune(137_900_000.0),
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
    end_satellite_pass(state, true);
    tick_once(state, deps);
    assert!(handles.stations_group.is_sensitive());
    assert!(handles.status_label.text().starts_with("Scanning"));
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
