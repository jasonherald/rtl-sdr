use super::*;
use crate::sidebar::satellites_recorder::{Action, default_tune, synthetic_meteor_m2_3, test_time};
use sdr_config::ConfigManager;
use sdr_sat::{ISS_NORAD_ID, ImagingProtocol, SatelliteCatalog};
use sdr_types::DemodMode;
use serde_json::json;
use std::sync::Arc;

fn iss() -> sdr_sat::Pass {
    let mut pass = synthetic_meteor_m2_3(test_time(), 3, 600, 55.0);
    pass.satellite = "ISS (ZARYA)".to_owned();
    pass
}

#[test]
fn satellite_overrides_file_to_scheduled_aos() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.json");
    let original = json!({"satellite_overrides":{
        "25544":{"downlink_hz":145_800_001, "bandwidth_hz":38_000, "note":"ARISS"},
        "57166":{"downlink_hz":137_100_000}
    }});
    std::fs::write(&path, original.to_string()).unwrap();
    let config = ConfigManager::load(&path, &json!({})).unwrap();
    config.save().unwrap();
    let config = ConfigManager::load(&path, &json!({})).unwrap();
    assert_eq!(config.read(Clone::clone), original);
    let (tx, _rx) = std::sync::mpsc::channel();
    let state = crate::state::AppState::new_shared(tx, Arc::new(config));
    let actions = state.auto_recorder.borrow_mut().tick(
        test_time(),
        &[iss()],
        true,
        false,
        25.0,
        default_tune(),
    );
    assert!(actions.iter().any(|a| matches!(
        a,
        Action::StartAutoRecord {
            norad_id: ISS_NORAD_ID,
            freq_hz: 145_800_001,
            mode: DemodMode::Nfm,
            bandwidth_hz: 38_000,
            protocol: ImagingProtocol::Sstv,
            ..
        }
    )));
}

#[test]
fn satellite_overrides_empty_map_keeps_tuning_and_subtitle() {
    use sidebar::satellites_panel::{
        format_pass_subtitle, pass_subtitle_in_catalog, tune_target_for_pass,
        tune_target_in_catalog,
    };
    for root in [
        json!({}),
        json!({"satellite_overrides":{}}),
        json!({"satellite_overrides":false}),
        json!({"satellite_overrides":{"25544":{"note":"event","downlink_hz": 0}}}),
    ] {
        let config = ConfigManager::in_memory(&root);
        let catalog = SatelliteCatalog::new(&config.satellite_overrides());
        assert_eq!(
            tune_target_for_pass(&iss()),
            tune_target_in_catalog(&iss(), &catalog)
        );
        assert_eq!(
            format_pass_subtitle(&iss()),
            pass_subtitle_in_catalog(&iss(), &catalog)
        );
        assert!(!catalog.is_overridden(ISS_NORAD_ID));
    }
}

fn play_button(widget: &gtk4::Widget) -> Option<gtk4::Button> {
    if let Some(button) = widget.downcast_ref::<gtk4::Button>()
        && button.icon_name().as_deref() == Some("media-playback-start-symbolic")
    {
        return Some(button.clone());
    }
    let mut child = widget.first_child();
    while let Some(next) = child {
        if let Some(button) = play_button(&next) {
            return Some(button);
        }
        child = next.next_sibling();
    }
    None
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_satellite_overrides_pass_badge_and_both_manual_tune_actions() {
    adw::init().unwrap();
    let config = ConfigManager::in_memory(&json!({"satellite_overrides":{"25544":{
        "downlink_hz":145_800_001, "bandwidth_hz":38_000, "note":"<b>private</b>"
    }}}));
    let catalog = Rc::new(SatelliteCatalog::new(&config.satellite_overrides()));
    let tunes = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&tunes);
    let tune: Rc<TuneFn> = Rc::new(move |hz, mode, bw| seen.borrow_mut().push((hz, mode, bw)));
    let row = build_pass_row(&iss(), test_time(), &tune, &catalog);
    let subtitle = row.subtitle().unwrap();
    assert!(subtitle.contains("Override active"));
    assert!(subtitle.contains("145.800001 MHz"));
    assert!(subtitle.contains("38000 Hz"));
    assert!(!subtitle.contains("private"));
    let button = play_button(row.upcast_ref()).unwrap();
    assert!(button.tooltip_text().unwrap().contains("145.800001 MHz"));
    button.emit_clicked();
    let app = adw::Application::builder().build();
    crate::window::register_tune_satellite_action(&app, &tune, &catalog);
    app.lookup_action(crate::notify::TUNE_SATELLITE_ACTION)
        .unwrap()
        .activate(Some(&ISS_NORAD_ID.to_variant()));
    assert_eq!(
        *tunes.borrow(),
        vec![(145_800_001, DemodMode::Nfm, 38_000); 2]
    );
    let other = synthetic_meteor_m2_3(test_time(), 3, 600, 55.0);
    let row = build_pass_row(&other, test_time(), &tune, &catalog);
    assert_eq!(
        row.subtitle().unwrap(),
        sidebar::satellites_panel::format_pass_subtitle(&other)
    );
    let (hz, mode, bw, _, _) = sidebar::satellites_panel::tune_target_for_pass(&other).unwrap();
    play_button(row.upcast_ref()).unwrap().emit_clicked();
    assert_eq!(tunes.borrow().last(), Some(&(hz, mode, bw)));
}
