use super::*;

#[test]
fn only_overrides_between_cancel_and_the_latest_request_retire_the_fallback() {
    let mut catcher = crate::sidebar::wefax_catcher::WefaxCatcher::new();
    let original = u64::MAX - 1;
    assert!(!catcher.accepts_override(0, 1));
    catcher.await_manual_tune(original, true);
    assert!(!catcher.accepts_override(original, 1));
    assert!(!catcher.accepts_override(original - 1, 1));
    assert!(catcher.accepts_override(u64::MAX, 1));
    assert!(catcher.accepts_override(0, 1));
    assert!(catcher.accepts_override(1, 1));
    assert!(!catcher.accepts_override(2, 1));
}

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
    let id = requested_tune(&rx);
    assert_eq!(mode.get(), DemodMode::Usb);
    finish_tune(&deps.tune, id, Ok(())).expect("tuned first candidate");
    assert_eq!(mode.get(), DemodMode::Wefax);
    assert_eq!(handles.scan_now.label().as_deref(), Some("Cancel scan"));
    assert!(!rx.try_iter().any(|cmd| matches!(cmd, UiToDsp::Tune { .. })));
    handles.scan_now.emit_clicked();
    assert!(!state.wefax_enabled.get());
    assert!(handles.enable_switch.is_sensitive() && handles.station_row.is_sensitive());
    assert_eq!(mode.get(), DemodMode::Usb);
    assert_eq!(deps.tune.freq_selector.frequency(), 14_230_000);
    assert!(matches!(
        rx.try_iter().collect::<Vec<_>>().as_slice(),
        [
            UiToDsp::ResetWefaxDecoder,
            UiToDsp::Tune {
                freq_hz: 14_230_000.0,
                ..
            },
            UiToDsp::SetDemodMode(DemodMode::Usb),
            UiToDsp::SetBandwidth(3_100.0),
            UiToDsp::SetVfoOffset(-1_250.0),
        ]
    ));
}

fn requested_tune(rx: &mpsc::Receiver<UiToDsp>) -> u64 {
    rx.try_recv()
        .ok()
        .and_then(|command| match command {
            UiToDsp::TryWefaxTune { id, .. } => Some(id),
            _ => None,
        })
        .expect("expected a live tune request")
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_manual_tune_supersedes_an_outstanding_scan_reply() {
    adw::init().expect("GTK display");
    let (state, rx) = receiver();
    let panels = crate::sidebar::build_panels();
    let overlay = adw::ToastOverlay::new();
    let (deps, _) = widget_deps(&state, &panels, &overlay);
    let ctx = &deps.tune;
    start_once(&state);
    let id = state.wefax_catcher.borrow_mut().begin_live_tune();
    let _ = rx.try_iter().count();
    assert!(crate::window::apply_manual_tune(
        9_500_000.0,
        "test manual tune",
        &state,
        &ctx.scanner_force_disable,
        &ctx.status_bar,
        &ctx.spectrum_handle,
        &ctx.radio_panel,
    ));
    finish_tune(ctx, id, Ok(())).expect("ignore old scan reply");
    assert_released(&state);
    assert_eq!(state.center_frequency.get(), 9_500_000.0);
    assert_eq!(next_actions(&state), [] as [Action; 0]);
    assert!(matches!(
        rx.try_iter().collect::<Vec<_>>().as_slice(),
        [UiToDsp::Tune {
            freq_hz: 9_500_000.0,
            ..
        }]
    ));
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_airspy_cancel_keeps_the_restore_ahead_of_a_source_switch() {
    use crate::sidebar::source_panel as settings;
    adw::init().expect("GTK display");
    let (state, rx) = receiver();
    settings::save_source_device_index(&state.config, settings::DEVICE_AIRSPY);
    let panels = crate::sidebar::build_panels();
    let overlay = adw::ToastOverlay::new();
    let (deps, _) = widget_deps(&state, &panels, &overlay);
    crate::window::connect_source_panel(
        &panels,
        &state,
        &overlay,
        Rc::default(),
        &state.config,
        &Rc::default(),
    );
    connect_wefax_panel(&panels, &state, &deps.tune, &overlay);
    let row = &panels.source.device_row;
    let button = &panels.wefax.handles.scan_now;
    state.dispatch_tune(state.center_frequency.get());
    let _ = rx.try_iter().count();
    button.emit_clicked();
    let scan = requested_tune(&rx);
    button.emit_clicked();
    row.set_selected(settings::DEVICE_RTLSDR);
    assert_eq!(row.selected(), settings::DEVICE_AIRSPY);
    assert_eq!(
        settings::load_source_device_index(&state.config),
        settings::DEVICE_AIRSPY
    );
    assert!(
        !rx.try_iter()
            .any(|cmd| matches!(cmd, UiToDsp::SetSourceType { .. }))
    );
    state.airspy_request.set(None);
    finish_tune(&deps.tune, scan, Ok(())).expect("first scan channel");
    row.set_selected(settings::DEVICE_RTLSDR);
    assert_restore_before_source_switch(&rx);
}

fn assert_restore_before_source_switch(rx: &std::sync::mpsc::Receiver<UiToDsp>) {
    let mut commands = rx.try_iter();
    assert!(commands.any(|cmd| matches!(
        cmd,
        UiToDsp::Tune {
            freq_hz: 14_230_000.0,
            ..
        }
    )));
    assert!(commands.any(|cmd| matches!(
        cmd,
        UiToDsp::SetSourceType {
            source_type: crate::messages::SourceType::RtlSdr,
            ..
        }
    )));
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_rejected_satellite_handoff_finishes_a_pending_airspy_cancel_once() {
    use crate::messages::SatelliteTuneError;
    use crate::sidebar::source_panel::{DEVICE_AIRSPY, save_source_device_index};
    use crate::state::SatelliteHandoff;
    adw::init().expect("GTK display");
    let (state, rx) = receiver();
    let panels = crate::sidebar::build_panels();
    let overlay = adw::ToastOverlay::new();
    let (deps, _) = widget_deps(&state, &panels, &overlay);
    connect_wefax_panel(&panels, &state, &deps.tune, &overlay);
    save_source_device_index(&state.config, DEVICE_AIRSPY);
    state.dispatch_tune(state.center_frequency.get());
    let _ = rx.try_iter().count();
    let button = &panels.wefax.handles.scan_now;
    button.emit_clicked();
    let scan = requested_tune(&rx);
    button.emit_clicked();
    assert!(state.wefax_catcher.borrow().is_cancelling());
    state
        .satellite_handoff
        .replace(SatelliteHandoff::Waiting(Vec::new()));
    // Manual acceptance, scan success and a failed takeover arrive in order.
    state.airspy_request.set(None);
    finish_tune(&deps.tune, scan, Ok(())).expect("first channel accepted");
    tick_once(&state, &deps);
    assert!(rx.try_recv().is_err());
    assert!(satellites::finish_wefax_handoff(&state, Err(SatelliteTuneError::Locked)).is_err());
    tick_once(&state, &deps);
    assert_released(&state);
    assert!(!state.wefax_enabled.get());
    let tunes: Vec<_> = rx
        .try_iter()
        .filter_map(|msg| match msg {
            UiToDsp::Tune { freq_hz, .. } => Some(freq_hz),
            _ => None,
        })
        .collect();
    assert_eq!(tunes, [14_230_000.0]);
    tick_once(&state, &deps);
    assert!(
        rx.try_recv().is_err(),
        "no resumed scan or duplicate restore"
    );
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_rejected_satellite_and_scan_tunes_still_restore_the_original_channel() {
    use crate::messages::SatelliteTuneError;
    use crate::state::SatelliteHandoff;
    adw::init().expect("GTK display");
    let (state, rx) = receiver();
    let panels = crate::sidebar::build_panels();
    let overlay = adw::ToastOverlay::new();
    let (deps, _) = widget_deps(&state, &panels, &overlay);
    let saved = start_once(&state);
    let first = state.wefax_catcher.borrow_mut().begin_live_tune();
    finish_tune(&deps.tune, first, Ok(())).expect("first channel tuned");
    for _ in 0..crate::sidebar::wefax_catcher::SCAN_DWELL_TICKS {
        next_actions(&state);
    }
    let second = state.wefax_catcher.borrow_mut().begin_live_tune();
    let _ = rx.try_iter().count();
    state
        .satellite_handoff
        .replace(SatelliteHandoff::Waiting(Vec::new()));
    assert!(finish_tune(&deps.tune, second, Err("lost connection".into())).is_err());
    assert_eq!(next_actions(&state), [] as [Action; 0]);
    assert!(
        rx.try_recv().is_err(),
        "no competing restore during handoff"
    );
    assert!(satellites::finish_wefax_handoff(&state, Err(SatelliteTuneError::NoSource)).is_err());
    assert_eq!(
        next_actions(&state),
        [Action::ResetDecoder, Action::RestoreTune(saved)]
    );
    assert_released(&state);
    assert_eq!(next_actions(&state), [] as [Action; 0]);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_scan_waits_for_control_and_stops_on_a_lost_connection() {
    adw::init().expect("GTK display");
    let (state, rx) = receiver();
    let panels = crate::sidebar::build_panels();
    let overlay = adw::ToastOverlay::new();
    let (deps, _) = widget_deps(&state, &panels, &overlay);
    connect_wefax_panel(&panels, &state, &deps.tune, &overlay);
    let button = &panels.wefax.handles.scan_now;
    let _ = rx.try_iter().count();
    button.emit_clicked();
    let rejected = requested_tune(&rx);
    for _ in 0..100 {
        tick_once(&state, &deps);
    }
    assert!(rx.try_recv().is_err(), "no dwell before confirmation");
    assert!(finish_tune(&deps.tune, rejected, Err("listen-only".into())).is_err());
    assert_released(&state);
    assert!(rx.try_recv().is_err(), "no queued tune or restore");
    button.emit_clicked();
    let first = requested_tune(&rx);
    button.emit_clicked();
    let _ = rx.try_iter().count();
    button.emit_clicked();
    let second = requested_tune(&rx);
    finish_tune(&deps.tune, first, Ok(())).expect("ignore stale acknowledgement");
    assert!(rx.try_recv().is_err(), "stale acknowledgement");
    finish_tune(&deps.tune, second, Ok(())).expect("tuned on second attempt");
    let _ = rx.try_iter().count();
    assert!(on_connection_change(
        &deps.tune,
        &sdr_types::RtlTcpConnectionState::Disconnected
    ));
    assert_released(&state);
    assert!(rx.try_iter().any(|cmd| matches!(
        cmd,
        UiToDsp::Tune {
            freq_hz: 14_230_000.0,
            ..
        }
    )));
}

#[test]
fn a_delayed_chart_saves_without_finishing_a_later_scan() {
    let context = glib::MainContext::new();
    context
        .with_thread_default(|| {
            let dir = tempfile::tempdir().expect("chart output directory");
            let path = dir.path().join("prior.png");
            let (mut state, _rx) = receiver();
            Rc::get_mut(&mut state)
                .expect("sole state owner")
                .wefax_saves = crate::wefax_viewer::ChartSaves::new(move || path.clone());
            let handle = state.wefax_image.handle();
            handle.write_line(0, 2, &[12, 34]);
            let prior = handle.take_completed().expect("completed chart");
            handle.clear();
            start_once(&state);
            enter_imaging(&state);
            crate::window::dsp_events::on_wefax_image_complete(&state, prior, |result, _| {
                result.expect("save previous chart");
            });
            assert_eq!(next_actions(&state), [] as [Action; 0]);
            assert!(matches!(
                state.wefax_catcher.borrow().state(),
                CatcherState::Imaging { .. }
            ));
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while state.wefax_saves.in_progress() {
                assert!(std::time::Instant::now() < deadline, "chart save timed out");
                if !context.iteration(false) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            assert!(dir.path().join("prior.png").is_file());
        })
        .expect("own the chart delivery context");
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
