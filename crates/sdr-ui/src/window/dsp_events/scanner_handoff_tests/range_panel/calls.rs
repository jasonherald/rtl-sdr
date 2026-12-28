//! Confirmed calls, live handoffs and exclusion recovery.
use super::*;

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn only_accepted_exclusions_persist_and_all_locked_recovers() {
    let rig = Rig::new(&json!({}));
    rig.ready("150");
    let panel = rig.panel();
    let req = rig.start();
    let v = visit(&req);
    let target = Target {
        visit: v,
        frequency_hz: LOW,
        first_end_sample: 1,
    };
    window(&req, v, 1);
    call(&req, target, Phase::Listening, false);
    tick(panel);
    action(panel, "Lock out").emit_clicked();
    rig.command(Command::Lockout(target));
    assert!(
        rig.ctx
            .state
            .range_search
            .selection()
            .unwrap()
            .lockouts
            .is_empty()
    );
    req.emit_for_test(v, Event::LockedOut(LOW)).unwrap();
    req.emit_for_test(v, Event::Empty).unwrap();
    tick(panel);
    rig.until(|| panel.range.exclusions.is_visible());
    assert!(panel.range.unlock.is_sensitive());
    assert!(panel.widget.measure(gtk4::Orientation::Horizontal, -1).0 <= 220);
    assert!(!panel.master_switch.is_sensitive());
    assert!(panel.master_row.subtitle().unwrap().contains("All locked"));
    panel.range.unlock.emit_clicked();
    rig.until(|| panel.master_switch.is_sensitive());
    assert!(!panel.range.exclusions.is_visible());
    let next = rig.start();
    assert!(next.locked.is_empty());
    assert!(next.session > req.session);
    next.emit_for_test(v, Event::Stopped).unwrap();
    tick(panel);
    assert!(panel.master_switch.is_active());
    next.emit_for_test(visit(&next), Event::Rejected("new geometry".into()))
        .unwrap();
    tick(panel);
    assert!(!panel.master_switch.is_active());
    assert!(panel.state_row.subtitle().unwrap().contains("new geometry"));
}

fn second_window(rig: &Rig) -> (Box<RangeRequest>, Target) {
    let panel = rig.panel();
    let ctx = &rig.ctx;
    assert!(
        panel
            .range
            .preview
            .subtitle()
            .unwrap()
            .contains("2 windows")
    );
    let req = rig.start();
    ctx.state.waterfall_window_minimized.set(true);
    assert!(!ctx.state.resolve_and_send_waterfall_gate());
    assert!(matches!(
        rig.rx.try_recv(),
        Ok(UiToDsp::SetFftEnabled(false))
    ));
    window(&req, visit(&req), 2);
    let v = Visit {
        serial: 1,
        window: 1,
        ..visit(&req)
    };
    window(&req, v, 2);
    let target = Target {
        visit: v,
        frequency_hz: LOW,
        first_end_sample: 21,
    };
    call(&req, target, Phase::Listening, false);
    crate::window::poll_receiver_display(ctx, &sdr_core::SharedFftBuffer::new(4));
    assert!(panel.window_row.subtitle().unwrap().contains("2 of 2"));
    assert_eq!(
        panel.active_channel_row.subtitle().as_deref(),
        Some("150.000000 MHz")
    );
    let axis = ctx.spectrum_handle.scanner_axis_lock().unwrap();
    assert_eq!(axis.active_channel_hz, Some(150_000_000.0));
    assert_eq!(axis.cluster_center_hz, Some(LOW + 25_000));
    (req, target)
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn held_call_and_latest_window_survive_minimize_and_panel_rebuild() {
    let rig = Rig::new(&json!({}));
    rig.ready("150.1875");
    let panel = rig.panel();
    let ctx = &rig.ctx;
    let manual = ctx.state.center_frequency.get();
    let (req, target) = second_window(&rig);
    let old = action(panel, "Skip");
    action(panel, "Hold").emit_clicked();
    rig.command(Command::Hold(target));
    call(&req, target, Phase::HeldQuiet, true);
    tick(panel);
    let rebuilt = connect(&ctx.state, &ctx.spectrum_handle);
    let new = &rebuilt.scanner;
    assert!(new.master_switch.is_active());
    assert_eq!(new.mode_row.selected(), MODE_RANGE);
    assert_eq!(new.state_row.subtitle().as_deref(), Some("Held · quiet"));
    action(new, "Resume").emit_clicked();
    rig.command(Command::Resume(target));
    let next = Target {
        first_end_sample: 64,
        ..target
    };
    call(&req, next, Phase::Waiting, false);
    window(&req, visit(&req), 2);
    tick(panel);
    tick(new);
    assert_eq!(
        new.state_row.subtitle().as_deref(),
        Some("Waiting for reply")
    );
    old.emit_clicked();
    action(new, "Skip").emit_clicked();
    rig.command(Command::Skip(next));
    assert!(rig.rx.try_recv().is_err());
    assert_eq!(ctx.state.center_frequency.get().to_bits(), manual.to_bits());
}

fn verify_opening(req: &RangeRequest, panel: &ScannerPanel, v: Visit) {
    for (phase, label) in [
        (Phase::Searching, "Searching"),
        (Phase::Verifying, "Verifying"),
    ] {
        req.emit_for_test(
            v,
            Event::Status(Status {
                visit: v,
                phase,
                held: false,
                target: None,
            }),
        )
        .unwrap();
        tick(panel);
        assert_eq!(panel.state_row.subtitle().as_deref(), Some(label));
        assert!(!panel.range.actions.is_visible());
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_click_and_bookmark_events_cannot_affect_a_new_call() {
    let rig = Rig::new(&json!({}));
    rig.ready("150.05");
    let panel = rig.panel();
    let req = rig.start();
    let v = visit(&req);
    window(&req, v, 1);
    verify_opening(&req, panel, v);
    let target = Target {
        visit: v,
        frequency_hz: LOW,
        first_end_sample: 23,
    };
    call(&req, target, Phase::Listening, false);
    tick(panel);
    let old_lockout = action(panel, "Lock out");
    let next = Target {
        first_end_sample: 33,
        ..target
    };
    call(&req, next, Phase::Listening, false);
    tick(panel);
    old_lockout.emit_clicked();
    handle_dsp_message(hop(HOP), &rig.ctx);
    handle_dsp_message(DspToUi::ScannerEmptyRotation, &rig.ctx);
    assert!(panel.master_switch.is_active());
    assert_eq!(
        panel.active_channel_row.subtitle().as_deref(),
        Some("150.000000 MHz")
    );
    action(panel, "Skip").emit_clicked();
    rig.command(Command::Skip(next));
    assert!(rig.rx.try_recv().is_err());
    assert!(
        rig.ctx
            .state
            .range_search
            .selection()
            .unwrap()
            .lockouts
            .is_empty()
    );
}
