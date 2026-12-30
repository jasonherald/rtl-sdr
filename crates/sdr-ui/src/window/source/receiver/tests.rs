use super::*;
use crate::test_util::airspy_serial;
use std::sync::{Arc, mpsc};

#[test]
fn a_scan_never_replaces_a_missing_or_ambiguous_target() {
    let target = AirspyUnit::Serial(airspy_serial(42));
    for (scan, reason) in [
        (None, "unavailable"),
        (Some(&[][..]), "unavailable"),
        (Some(&[0, 7][..]), "unavailable"),
        (Some(&[42, 7, 42][..]), "ambiguous"),
    ] {
        let (labels, index, _) = choices(target, scan);
        assert_ne!(index, 0);
        assert_eq!(
            labels[index as usize],
            format!("000000000000002A ({reason})")
        );
        assert!(!labels.iter().any(|s| s == "0000000000000000"));
    }
    let (labels, index, _) = choices(target, Some(&[7, 42]));
    assert_eq!(labels[index as usize], "000000000000002A");
    assert_eq!(choices(AirspyUnit::FirstAvailable, Some(&[7, 42])).1, 0);
    assert_ne!(choices(AirspyUnit::Invalid, None).1, 0);
}

fn setup() -> (Rc<AppState>, SidebarPanels, mpsc::Receiver<UiToDsp>) {
    adw::init().expect("GTK display");
    let (tx, rx) = mpsc::channel();
    let cfg = Arc::new(sdr_config::ConfigManager::in_memory(&serde_json::json!({
        "src_rtl_bias_tee": true
    })));
    panel::save_source_device_index(&cfg, panel::DEVICE_AIRSPY);
    panel::save_airspy_serial(&cfg, Some(airspy_serial(42)));
    let state = AppState::new_shared(tx, cfg);
    let panels = crate::sidebar::build_panels();
    panels.source.device_row.set_selected(panel::DEVICE_AIRSPY);
    wire(&panels, &state, &adw::ToastOverlay::new());
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetAirspyUnit(AirspyUnit::Serial(sn))) if sn == airspy_serial(42)
    ));
    assert!(
        matches!(rx.try_recv(), Ok(UiToDsp::RestoreBiasPreferences(p)) if p == crate::messages::BiasPreferences::default())
    );
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::RefreshAirspyDevices)));
    (state, panels, rx)
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn scan_and_reconnect_do_not_emit_selection_commands() {
    let (state, panels, rx) = setup();
    let row = &panels.source.airspy_device_row;
    for scan in [
        Some(&[7, 42][..]),
        None,
        Some(&[7, 42, 42][..]),
        Some(&[7][..]),
        Some(&[42, 7][..]),
    ] {
        refresh(&state, row, scan);
        assert_ne!(row.selected(), 0);
        assert_eq!(
            panel::load_airspy_unit(&state.config),
            AirspyUnit::Serial(airspy_serial(42))
        );
        assert!(rx.try_recv().is_err());
    }
    refresh(&state, row, Some(&[7]));
    row.set_selected(0);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetAirspyUnit(AirspyUnit::FirstAvailable))
    ));
    assert_eq!(
        panel::load_airspy_unit(&state.config),
        AirspyUnit::FirstAvailable
    );
    row.set_selected(1);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetAirspyUnit(AirspyUnit::Serial(sn))) if sn == airspy_serial(7)
    ));
    assert!(rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn power_switch_only_sends_user_toggles_for_the_displayed_session() {
    let (state, panels, rx) = setup();
    let row = &panels.source.airspy_device_row;
    let switch = &panels.source.bias_tee_row;
    let mut status = BiasTeeStatus {
        source: SourceType::Airspy,
        unit: AirspyUnit::Serial(airspy_serial(42)),
        generation: 1,
        rtl_serial: None,
        enabled: Some(true),
        live: false,
    };
    show_status(&state, row, switch, &status);
    assert!(switch.is_active());
    row.set_selected(0);
    assert!(!switch.is_active());
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetAirspyUnit(AirspyUnit::FirstAvailable))
    ));
    status.unit = AirspyUnit::FirstAvailable;
    status.enabled = Some(false);
    show_status(&state, row, switch, &status);
    assert!(!switch.is_sensitive());
    status.live = true;
    status.generation = 3;
    show_status(&state, row, switch, &status);
    assert!(!row.is_sensitive());
    assert!(switch.is_sensitive());
    switch.set_active(true);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetBiasTee {
            receiver: BiasTeeStatus { generation: 3, .. },
            enabled: true
        })
    ));
    assert!(!switch.is_sensitive());
    status.enabled = None;
    show_status(&state, row, switch, &status);
    assert!(switch.subtitle().is_some_and(|s| s.contains("unconfirmed")));
    status.live = false;
    status.enabled = Some(false);
    show_status(&state, row, switch, &status);
    assert!(!switch.is_active());
    assert!(!switch.is_sensitive());
    assert!(row.is_sensitive());
    assert!(rx.try_recv().is_err());
}

#[test]
fn unidentified_rtl_requires_a_live_session_for_power() {
    let mut status = BiasTeeStatus {
        source: SourceType::RtlSdr,
        unit: AirspyUnit::FirstAvailable,
        generation: 5,
        rtl_serial: None,
        live: false,
        enabled: Some(false),
    };
    assert!(!switch_presentation(&status).0);
    status.live = true;
    assert!(switch_presentation(&status).0);
    status.live = false;
    status.rtl_serial = Some("A".into());
    assert!(switch_presentation(&status).0);
    assert!(
        switch_presentation(&status)
            .1
            .contains("Power may still be on")
    );
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn an_off_click_revokes_the_named_grant_without_waiting_for_an_ack() {
    let (state, panels, rx) = setup();
    let mut prefs = crate::messages::BiasPreferences {
        airspy: [42, 43].map(airspy_serial).into(),
        rtl: ["A".into()].into(),
    };
    panel::save_bias_preferences(&state.config, &prefs);
    let switch = &panels.source.bias_tee_row;
    let status = BiasTeeStatus {
        source: SourceType::Airspy,
        unit: AirspyUnit::Serial(airspy_serial(42)),
        generation: 5,
        rtl_serial: None,
        live: true,
        enabled: Some(true),
    };
    show_status(&state, &panels.source.airspy_device_row, switch, &status);
    switch.set_active(false);
    prefs.airspy.remove(&airspy_serial(42));
    assert_eq!(panel::load_bias_preferences(&state.config), prefs);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetBiasTee { receiver, enabled: false }) if receiver == status
    ));
    assert_eq!(
        state.config.read(|v| v["src_rtl_bias_tee"].as_bool()),
        Some(false)
    );
}
