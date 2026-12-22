use super::*;

fn start_once(state: &AppState) -> SavedTune {
    state.wefax_catcher.borrow_mut().scan_once();
    start_scan(state)
}

#[test]
fn chart_between_ticks_ends_one_pass_and_restores_exactly_once() {
    let (state, _rx) = receiver();
    let saved = start_once(&state);
    enter_imaging(&state);
    state.wefax_catcher.borrow_mut().chart_received();
    // The decoder can leave Stopped before GTK's next 500 ms tick.
    state.wefax_last_state.set(WefaxState::Idle);
    assert_eq!(
        next_actions(&state),
        [Action::ResetDecoder, Action::RestoreTune(saved)]
    );
    assert!(!state.wefax_enabled.get());
    assert_released(&state);
    assert_eq!(next_actions(&state), [] as [Action; 0]);
    // A later continuous scan must still wait for additional charts.
    start_scan(&state);
    enter_imaging(&state);
    state.wefax_catcher.borrow_mut().chart_received();
    state.wefax_last_state.set(WefaxState::Stopped);
    assert!(matches!(
        next_actions(&state).as_slice(),
        [Action::SavePng(_)]
    ));
    assert!(state.wefax_enabled.get());
}

#[test]
fn satellite_preempts_one_pass_without_restarting_or_double_restore() {
    let (state, rx) = receiver();
    let saved = start_once(&state);
    enter_imaging(&state);
    assert_eq!(original_tune(&state, WEFAX_TUNE_BANDWIDTH_HZ, 0.0), saved);
    begin_satellite_pass(&state);
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::ResetWefaxDecoder)));
    assert!(!state.wefax_enabled.get());
    assert_released(&state);
    end_satellite_pass(&state, true);
    assert_eq!(next_actions(&state), [] as [Action; 0]);
    assert!(rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_scan_now_starts_immediately_and_cancel_restores_the_previous_tune() {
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
    let _ = rx.try_iter().count();
    check_conflicts(&state, &panels);
    assert!(rx.try_recv().is_err());
    handles.station_row.set_selected(1);
    handles.scan_now.emit_clicked();
    assert!(state.wefax_enabled.get() && state.wefax_tick_armed.get());
    assert!(!handles.enable_switch.is_active() && !handles.enable_switch.is_sensitive());
    assert!(!handles.station_row.is_sensitive());
    assert_eq!(mode.get(), DemodMode::Wefax);
    assert_eq!(handles.scan_now.label().as_deref(), Some("Cancel scan"));
    let _ = rx.try_iter().count();
    handles.scan_now.emit_clicked();
    assert!(!state.wefax_enabled.get());
    assert!(handles.enable_switch.is_sensitive() && handles.station_row.is_sensitive());
    assert_eq!(mode.get(), DemodMode::Usb);
    assert_eq!(deps.tune.freq_selector.frequency(), 14_230_000);
    assert!(matches!(
        rx.try_iter().collect::<Vec<_>>().as_slice(),
        [
            UiToDsp::ResetWefaxDecoder,
            UiToDsp::Tune(14_230_000.0),
            UiToDsp::SetDemodMode(DemodMode::Usb),
            UiToDsp::SetBandwidth(3_100.0),
            UiToDsp::SetVfoOffset(-1_250.0),
        ]
    ));
}

fn check_conflicts(state: &AppState, panels: &SidebarPanels) {
    let button = &panels.wefax.handles.scan_now;
    state.is_running.set(false);
    button.emit_clicked();
    state.is_running.set(true);
    panels.scanner.master_switch.set_active(true);
    button.emit_clicked();
    panels.scanner.master_switch.set_active(false);
    state.wefax_image.handle().write_line(0, 2, &[1, 2]);
    button.emit_clicked();
    assert!(state.wefax_image.has_unsaved_chart());
    state.wefax_image.handle().clear();
    assert!(!state.wefax_enabled.get());
}
