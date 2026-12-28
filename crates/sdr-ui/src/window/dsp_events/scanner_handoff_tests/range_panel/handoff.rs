//! Exercise release, automatic restart and source changes through the panel.
use super::*;
use crate::state::SatelliteHandoff;

fn interrupt(rig: &Rig) -> u64 {
    rig.ready("150.05");
    let req = rig.start();
    window(&req, visit(&req));
    history::burst(&req, LOW, 1);
    tick(rig.panel());
    let state = &rig.ctx.state;
    let saved = state.range_search.interrupted().unwrap();
    state.satellite_handoff.replace(SatelliteHandoff::Active);
    rig.panel().master_switch.set_active(false);
    rig.command(Command::Stop {
        session: req.session,
    });
    req.emit_for_test(visit(&req), Event::Stopped).unwrap();
    tick(rig.panel());
    state.range_search.after_pass.set(Some(saved));
    tick(rig.panel());
    assert!(!rig.panel().master_switch.is_active());
    assert!(state.range_search.after_pass.get().is_some());
    state.satellite_handoff.replace(SatelliteHandoff::Idle);
    req.session
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn pass_release_restarts_once_with_a_new_receiver_preview() {
    let rig = Rig::new(&json!({}));
    let previous = interrupt(&rig);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut checked = false;
    let req = loop {
        assert!(Instant::now() < deadline);
        tick(rig.panel());
        match rig.rx.try_recv() {
            Ok(UiToDsp::InspectRange(tx)) => {
                assert!(!rig.panel().master_switch.is_active());
                tx.try_send(Ok(rig.snapshot())).unwrap();
                checked = true;
            }
            Ok(UiToDsp::StartRangeSearch(req)) => break req,
            Err(mpsc::TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(2)),
            _ => unreachable!("unexpected resume command"),
        }
    };
    assert!(checked && req.session > previous);
    assert!(req.prepared_windows_for_test().is_some());
    window(&req, visit(&req));
    history::burst(&req, LOW, 1);
    tick(rig.panel());
    let rows = rig.ctx.state.range_search.history.borrow().rows();
    assert_eq!(rows[0].calls, 2);
    assert_eq!(rows[0].active, Duration::from_millis(250));
    assert!(rig.panel().master_switch.is_active());
    assert!(rig.rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn automatic_restart_cannot_take_a_new_source_or_start_after_changed_settings() {
    let rig = Rig::new(&json!({}));
    interrupt(&rig);
    rig.ctx
        .state
        .source_id
        .set(crate::messages::SourceSelectionId(88));
    rig.until(|| {
        rig.panel()
            .state_row
            .subtitle()
            .unwrap()
            .contains("did not resume")
    });
    assert!(!rig.panel().master_switch.is_active());
    assert!(rig.rx.try_recv().is_err());

    let rig = Rig::new(&json!({}));
    interrupt(&rig);
    rig.panel().range.upper.set_text("151");
    tick(rig.panel());
    assert!(
        rig.panel()
            .state_row
            .subtitle()
            .unwrap()
            .contains("settings changed")
    );
    rig.until(|| rig.panel().master_switch.is_sensitive());
    assert!(!rig.panel().master_switch.is_active());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn changed_source_stops_the_original_session_and_disconnect_clears_its_axis() {
    let rig = Rig::new(&json!({}));
    rig.ready("150");
    let req = rig.start();
    rig.ctx
        .state
        .source_id
        .set(crate::messages::SourceSelectionId(33));
    tick(rig.panel());
    rig.command(Command::Stop {
        session: req.session,
    });
    drop(req);
    tick(rig.panel());
    assert!(
        rig.panel()
            .state_row
            .subtitle()
            .unwrap()
            .contains("disconnected")
    );
    assert!(!rig.panel().master_switch.is_active());
    assert!(rig.ctx.spectrum_handle.scanner_axis_lock().is_none());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn failed_inspection_explains_why_the_pass_could_not_resume() {
    let rig = Rig::new(&json!({}));
    interrupt(&rig);
    let deadline = Instant::now() + Duration::from_secs(5);
    let panel = rig.panel();
    loop {
        tick(panel);
        if let Ok(UiToDsp::InspectRange(reply)) = rig.rx.try_recv() {
            reply
                .try_send(Err(crate::messages::RangePreflightError::Unavailable))
                .unwrap();
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    tick(panel);
    assert!(
        panel
            .state_row
            .subtitle()
            .unwrap()
            .contains("did not resume")
    );
    assert_eq!(
        panel.master_row.subtitle().as_deref(),
        Some("Receiver unavailable")
    );
    assert!(!panel.master_switch.is_sensitive());
    rig.until(|| panel.master_switch.is_sensitive());
    assert!(!panel.master_switch.is_active());
}
