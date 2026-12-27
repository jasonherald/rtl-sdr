use super::*;
use crate::messages::ClusterStatus;

fn panel() -> (DspEventCtx, mpsc::Receiver<UiToDsp>) {
    // The fixture asserts the default master switch starts Sequential.
    let (ctx, rx) = scanning();
    let scanner = &ctx.scanner_panel;
    assert_eq!(scanner.mode_row.selected(), 0);
    assert!(!scanner.priority_row.is_visible());
    scanner.master_switch.set_active(false);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetScannerEnabled(false))
    ));
    handle_dsp_message(stopped(), &ctx);
    scanner.mode_row.set_selected(1);
    assert!(scanner.priority_row.is_visible());
    assert!(!scanner.priority_row.is_active());
    (ctx, rx)
}

fn visit() -> DspToUi {
    DspToUi::ClusterScanner(ClusterStatus::Window {
        index: 1,
        total: 3,
        center_hz: 146_500_000,
        dwell_only: false,
    })
}

fn hit() -> DspToUi {
    DspToUi::ClusterScanner(ClusterStatus::Owner(Some((
        sdr_scanner::ChannelKey {
            name: "A & B".into(),
            frequency_hz: HOP.into(),
        },
        12_500.0,
    ))))
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn cluster_switch_and_confirmed_owner_leave_manual_controls_parked() {
    let (ctx, rx) = panel();
    let scanner = &ctx.scanner_panel;
    let center = ctx.state.center_frequency.get();
    let mode = ctx.state.demod_mode.get();
    scanner.master_switch.set_active(true);
    assert!(
        matches!(rx.try_recv(),Ok(UiToDsp::StartBookmarkCluster{source_id,priority_interruption:false}) if source_id==ctx.state.source_id.get())
    );
    assert!(!scanner.mode_row.is_sensitive());
    assert!(!scanner.priority_row.is_sensitive());
    handle_dsp_message(visit(), &ctx);
    assert!(scanner.window_row.subtitle().unwrap().contains("2 of 3"));
    assert!(!scanner.lockout_row.is_visible());
    handle_dsp_message(hit(), &ctx);
    assert!(
        scanner
            .active_channel_row
            .subtitle()
            .unwrap()
            .contains("A & B")
    );
    assert_eq!(ctx.state.center_frequency.get().to_bits(), center.to_bits());
    assert_eq!(ctx.state.demod_mode.get(), mode);
    assert!(scanner.lockout_row.is_visible());
    scanner.lockout_button.emit_clicked();
    assert!(matches!(rx.try_recv(),Ok(UiToDsp::LockoutScannerChannel(key)) if key.name=="A & B"));
    handle_dsp_message(visit(), &ctx);
    assert!(ctx.state.scanner_target.borrow().is_none());
    assert!(!scanner.lockout_row.is_visible());
    assert!(rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn stale_cluster_replies_cannot_stop_a_restart_and_fallback_is_visible() {
    let (ctx, rx) = panel();
    let scanner = &ctx.scanner_panel;
    scanner.priority_row.set_active(true);
    scanner.master_switch.set_active(true);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::StartBookmarkCluster {
            priority_interruption: true,
            ..
        })
    ));
    scanner.master_switch.set_active(false);
    scanner.master_switch.set_active(true);
    for old in [
        visit(),
        hit(),
        DspToUi::ClusterScanner(ClusterStatus::Sequential("stale".into())),
        DspToUi::ClusterScanner(ClusterStatus::Failed("earlier".into())),
        DspToUi::ClusterScanner(ClusterStatus::Stopped),
    ] {
        handle_dsp_message(old, &ctx);
    }
    assert!(scanner.master_switch.is_active());
    assert!(!scanner.window_row.is_visible());
    assert!(ctx.state.scanner_target.borrow().is_none());
    handle_dsp_message(stopped(), &ctx);
    handle_dsp_message(
        DspToUi::ClusterScanner(ClusterStatus::Sequential("mixed modes".into())),
        &ctx,
    );
    handle_dsp_message(hop(HOP), &ctx);
    assert!(scanner.master_switch.is_active());
    assert!(scanner.window_row.is_visible());
    assert!(
        scanner
            .window_row
            .subtitle()
            .unwrap()
            .contains("Sequential")
    );
    assert_eq!(ctx.state.center_frequency.get(), f64::from(HOP));
    scanner.master_switch.set_active(false);
    assert!(scanner.mode_row.is_sensitive());
    assert!(!scanner.window_row.is_visible());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn failed_cluster_does_not_start_a_second_scan() {
    let (ctx, rx) = panel();
    let scanner = &ctx.scanner_panel;
    scanner.master_switch.set_active(true);
    handle_dsp_message(visit(), &ctx);
    handle_dsp_message(hit(), &ctx);
    handle_dsp_message(
        DspToUi::ClusterScanner(ClusterStatus::Failed("stream gap".into())),
        &ctx,
    );
    assert!(!scanner.master_switch.is_active());
    assert!(
        scanner
            .window_row
            .subtitle()
            .unwrap()
            .contains("stream gap")
    );
    assert!(ctx.state.scanner_target.borrow().is_none());
    assert!(matches!(
        rx.try_iter().collect::<Vec<_>>().as_slice(),
        [
            UiToDsp::StartBookmarkCluster { .. },
            UiToDsp::SetScannerEnabled(false)
        ]
    ));
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn receiver_axis_tracks_window_while_highlight_follows_the_owner() {
    let (ctx, _rx) = panel();
    ctx.scanner_panel.master_switch.set_active(true);
    let spectrum = &ctx.spectrum_handle;
    spectrum.enter_scanner_mode(146_450_000.0, 146_550_000.0);
    handle_dsp_message(visit(), &ctx);
    handle_dsp_message(hit(), &ctx);
    let axis = spectrum.scanner_axis_lock().unwrap();
    assert_eq!(axis.cluster_center_hz, Some(146_500_000));
    assert_eq!(axis.active_channel_hz, Some(f64::from(HOP)));
    handle_dsp_message(DspToUi::ClusterScanner(ClusterStatus::Owner(None)), &ctx);
    let idle = spectrum.scanner_axis_lock().unwrap();
    assert_eq!(idle.cluster_center_hz, axis.cluster_center_hz);
    assert!(idle.active_channel_hz.is_none());
    handle_dsp_message(
        DspToUi::ClusterScanner(ClusterStatus::Sequential("mixed".into())),
        &ctx,
    );
    assert!(
        spectrum
            .scanner_axis_lock()
            .unwrap()
            .cluster_center_hz
            .is_none()
    );
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn inactive_panel_ignores_cluster_status_even_after_stop_acknowledgment() {
    let (ctx, rx) = panel();
    let scanner = &ctx.scanner_panel;
    let label = scanner.state_row.subtitle();
    for event in [
        visit(),
        hit(),
        DspToUi::ClusterScanner(ClusterStatus::Sequential("old".into())),
        DspToUi::ClusterScanner(ClusterStatus::Stopped),
        DspToUi::ClusterScanner(ClusterStatus::Failed("expired".into())),
    ] {
        handle_dsp_message(event, &ctx);
    }
    assert!(!scanner.master_switch.is_active());
    assert_eq!(scanner.state_row.subtitle(), label);
    assert!(!scanner.window_row.is_visible());
    assert!(ctx.state.scanner_target.borrow().is_none());
    assert!(ctx.spectrum_handle.scanner_axis_lock().is_none());
    assert!(rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn current_cluster_stop_clears_owner_window_and_axis() {
    let (ctx, rx) = panel();
    let scanner = &ctx.scanner_panel;
    scanner.master_switch.set_active(true);
    ctx.spectrum_handle
        .enter_scanner_mode(146_450_000.0, 146_550_000.0);
    handle_dsp_message(visit(), &ctx);
    handle_dsp_message(hit(), &ctx);
    handle_dsp_message(DspToUi::ClusterScanner(ClusterStatus::Stopped), &ctx);
    assert!(!scanner.master_switch.is_active());
    assert!(!scanner.window_row.is_visible());
    assert!(ctx.state.scanner_target.borrow().is_none());
    assert!(ctx.spectrum_handle.scanner_axis_lock().is_none());
    assert!(matches!(
        rx.try_iter().collect::<Vec<_>>().as_slice(),
        [
            UiToDsp::StartBookmarkCluster { .. },
            UiToDsp::SetScannerEnabled(false)
        ]
    ));
}
