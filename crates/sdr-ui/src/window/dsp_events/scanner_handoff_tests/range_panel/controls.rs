//! Scanner controls, preview readiness, restoration and layout.
use super::*;

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn fresh_install_validates_before_f8_and_stops_while_tuning() {
    let rig = Rig::new(&json!({}));
    let panel = rig.panel();
    assert!(panel.range.lower.text().is_empty());
    assert!(panel.range.upper.text().is_empty());
    panel.range.lower.set_text("150.0000001");
    panel.range.upper.set_text("149");
    toggle_scanner(&panel.master_switch);
    assert!(!panel.master_switch.is_active());
    panel.range.lower.set_text("150");
    assert!(panel.range.preview.has_css_class("error"));
    assert!(rig.rx.try_recv().is_err());
    rig.ready("150.013");
    let text = panel.range.preview.subtitle().unwrap();
    assert!(text.contains("150.012500") && text.contains("2 centers") && text.contains("1 window"));
    assert!(panel.range.upper.has_css_class("warning"));
    let req = rig.start();
    assert!(req.locked.is_empty());
    assert!(panel.master_switch.is_sensitive());
    assert!(rig.ctx.spectrum_handle.scanner_axis_lock().is_some());
    toggle_scanner(&panel.master_switch);
    rig.command(Command::Stop {
        session: req.session,
    });
    toggle_scanner(&panel.master_switch);
    assert!(rig.rx.try_recv().is_err());
    req.emit_for_test(visit(&req), Event::Stopped).unwrap();
    tick(panel);
    assert!(rig.ctx.spectrum_handle.scanner_axis_lock().is_none());
    assert!(panel.mode_row.is_sensitive());
    assert_eq!(panel.state_row.subtitle().as_deref(), Some("Stopped"));
}

pub(super) fn restored() -> Rig {
    let settings = sdr_scanner::range::RangeSettings {
        direction: sdr_scanner::range::Direction::Down,
        hang_ms: 900,
        dwell_ms: 140,
        ..sdr_scanner::range::RangeSettings::new(LOW, LOW + 25_000)
    };
    Rig::new(&json!({
        "scanner_cluster":true,"scanner_cluster_priority_interruption":true,
        "range_search":{"version":1, "mode":"nfm","settings":settings, "lockouts":[{
            "grid":{"lower_hz":LOW,"upper_hz":LOW+25_000,"spacing_hz":12_500,"mode":"nfm"},
            "channels_hz":[LOW]
        }]}
    }))
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn restored_settings_and_lockouts_are_independent_of_bookmark_choices() {
    use sidebar::navigation_panel::Bookmark;
    let rig = restored();
    let state = &rig.ctx.state;
    let panels = connect(state, &rig.ctx.spectrum_handle);
    let mut bookmark = Bookmark::new("Stored", LOW, DemodMode::Nfm, 12_500.0);
    bookmark.scan_enabled = true;
    bookmark.priority = 3;
    panels.bookmarks.bookmarks.borrow_mut().push(bookmark);
    let panel = &panels.scanner;
    assert_eq!(panel.range.lower.text(), "150.000000");
    assert_eq!(panel.range.direction.selected(), 1);
    assert_eq!(panel.range.hang.value().to_bits(), 900.0_f64.to_bits());
    assert_eq!(panel.range.dwell.value().to_bits(), 140.0_f64.to_bits());
    assert!(panel.priority_row.is_active());
    assert!(!panel.priority_row.is_visible());
    let saved = state.range_search.selection().unwrap();
    assert_eq!(saved.lockouts.into_iter().collect::<Vec<_>>(), [LOW]);
    state
        .config
        .read(|v| assert_eq!(v["scanner_cluster"], true));
    panel.mode_row.set_selected(1);
    assert!(panel.priority_row.is_visible());
    assert!(!panel.range.grid.is_visible());
    toggle_scanner(&panel.master_switch);
    assert!(matches!(
        rig.rx.try_recv(),
        Ok(UiToDsp::StartBookmarkCluster {
            priority_interruption: true,
            ..
        })
    ));
    toggle_scanner(&panel.master_switch);
    assert!(matches!(
        rig.rx.try_recv(),
        Ok(UiToDsp::SetScannerEnabled(false))
    ));
    panel.mode_row.set_selected(0);
    toggle_scanner(&panel.master_switch);
    assert!(matches!(
        rig.rx.try_recv(),
        Ok(UiToDsp::SetScannerEnabled(true))
    ));
    let stored = panels.bookmarks.bookmarks.borrow();
    assert!(stored[0].scan_enabled);
    assert_eq!(stored[0].priority, 3);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn disabled_preflight_has_a_reason_and_a_late_reply_cannot_allow_start() {
    let rig = Rig::new(&json!({}));
    let panel = rig.panel();
    rig.ctx.state.is_running.set(false);
    panel.range.lower.set_text("150");
    panel.range.upper.set_text("150.1");
    rig.until(|| panel.master_row.subtitle().unwrap().contains("Play"));
    assert!(!panel.master_switch.is_sensitive());
    rig.ctx.state.is_running.set(true);
    tick(panel);
    let UiToDsp::InspectRange(reply) = rig.rx.try_recv().unwrap() else {
        unreachable!()
    };
    reply
        .try_send(Ok(RangeReceiver {
            unavailable: Some("Enable squelch".into()),
            ..rig.snapshot()
        }))
        .unwrap();
    tick(panel);
    assert!(panel.master_row.subtitle().unwrap().contains("squelch"));
    assert!(!panel.master_switch.is_sensitive());
    rig.ready("150.2");
    rig.ctx.state.wefax_enabled.set(true);
    toggle_scanner(&panel.master_switch);
    assert!(!panel.master_switch.is_active());
    assert!(panel.master_row.subtitle().unwrap().contains("WEFAX"));
    assert!(rig.rx.try_recv().is_err());
    rig.ctx.state.wefax_enabled.set(false);
    panel.range.upper.set_text("151");
    std::thread::sleep(Duration::from_millis(200));
    tick(panel);
    let UiToDsp::InspectRange(late) = rig.rx.try_recv().unwrap() else {
        unreachable!()
    };
    panel.range.upper.set_text("invalid");
    assert!(late.try_send(Ok(rig.snapshot())).is_err());
    tick(panel);
    assert!(!panel.master_switch.is_sensitive());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn keyboard_focus_units_and_actions_fit_the_sidebar() {
    let rig = Rig::new(&json!({}));
    let panel = rig.panel();
    let rows = &panel.range;
    let window_widget = gtk4::Window::builder()
        .default_width(220)
        .default_height(600)
        .child(&panel.widget)
        .build();
    window_widget.present();
    assert!(rows.lower.title().contains("MHz"));
    assert!(rows.bandwidth.title().contains("kHz"));
    assert!(rows.lower.grab_focus());
    assert!(panel.widget.child_focus(gtk4::DirectionType::TabForward));
    rig.ready("150.05");
    assert!(panel.master_switch.grab_focus());
    let req = rig.start();
    let v = visit(&req);
    window(&req, v);
    call(
        &req,
        Target {
            visit: v,
            frequency_hz: LOW,
            first_end_sample: 32,
        },
        Phase::HeldQuiet,
        true,
    );
    tick(panel);
    for label in ["Resume", "Skip", "Lock out"] {
        let button = action(panel, label);
        assert!(button.grab_focus());
    }
    let width = |widget: &gtk4::Widget| widget.measure(gtk4::Orientation::Horizontal, -1).0;
    let page = width(panel.widget.upcast_ref());
    let actions = width(rows.actions.upcast_ref());
    let grid = width(rows.grid.upcast_ref());
    let timing = width(rows.timing.upcast_ref());
    let mode = width(panel.mode_row.upcast_ref());
    window_widget.close();
    assert!(
        page <= 220,
        "minimum {page}px: actions {actions}, grid {grid}, timing {timing}, mode {mode}"
    );
}
