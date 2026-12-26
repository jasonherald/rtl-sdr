use super::*;
use crate::sidebar::satellites_panel::{build_satellites_panel, load_watched_satellites};
use crate::sidebar::satellites_recorder::{Action, default_tune, synthetic_meteor_m2_3, test_time};
use crate::window::satellites::{
    passes::build_pass_bell_button, seed_persisted_panel_values, wire_auto_record_persistence,
};
use sdr_config::ConfigManager;
use sdr_sat::METEOR_M2_3_NORAD_ID;
use std::sync::{Arc, mpsc};

const SUBTITLE: &str = "137.910 MHz · custom downlink\nmax el 75°";

struct Controls {
    window: gtk4::Window,
    panel: SatellitesPanel,
    state: Rc<AppState>,
    rows: Rows,
}

impl Drop for Controls {
    fn drop(&mut self) {
        self.window.destroy();
    }
}

impl Controls {
    fn new(config: &Arc<ConfigManager>) -> Self {
        let (tx, _rx) = mpsc::channel();
        let state = AppState::new_shared(tx, Arc::clone(config));
        let panel = build_satellites_panel();
        let rows = Rows::default();
        seed_persisted_panel_values(&panel, config);
        wire_auto_record_persistence(&panel, config);
        wire(&panel, &state, &rows);
        let watched = Rc::new(RefCell::new(load_watched_satellites(config)));
        let filters = RecordingFilters::load(config);
        for offset in [0, 600] {
            let pass = synthetic_meteor_m2_3(test_time(), offset, 500, 75.0);
            let row = adw::ActionRow::builder().subtitle(SUBTITLE).build();
            let bell_btn = build_pass_bell_button(&row, &pass, &watched, config, &rows);
            let recording = PassMenu::attach(&row, &pass, &filters);
            panel.passes_group.add(&row);
            rows.borrow_mut().push(DisplayedPass {
                row,
                pass,
                bell_btn,
                recording,
            });
        }
        let window = gtk4::Window::builder().child(&panel.widget).build();
        let weak = panel.downgrade();
        drop(panel);
        let panel = weak.upgrade().expect("panel survives in the widget tree");
        Self {
            window,
            panel,
            state,
            rows,
        }
    }

    fn choose(&self, index: i32) {
        let button = self.rows.borrow()[0]
            .recording
            .as_ref()
            .expect("pass menu")
            .button
            .clone();
        let choices = button
            .menu_model()
            .expect("model")
            .item_link(0, "section")
            .expect("choices");
        let action = choices
            .item_attribute_value(index, "action", None)
            .expect("action");
        let target = choices
            .item_attribute_value(index, "target", None)
            .expect("target");
        button
            .activate_action(action.str().expect("name"), Some(&target))
            .expect("activate menu action");
    }

    fn check_rows(&self, included: bool, watched: bool) {
        for entry in self.rows.borrow().iter() {
            let button = &entry.recording.as_ref().expect("pass menu").button;
            let icon = if included {
                "view-reveal-symbolic"
            } else {
                "view-conceal-symbolic"
            };
            assert_eq!(button.icon_name().as_deref(), Some(icon));
            let subtitle = entry.row.subtitle().expect("label");
            if included {
                assert_eq!(subtitle, SUBTITLE);
            } else {
                assert_eq!(subtitle, format!("Excluded from auto-record\n{SUBTITLE}"));
            }
            assert_eq!(entry.bell_btn.as_ref().expect("bell").is_active(), watched);
        }
    }

    fn starts(&self) -> bool {
        let rows = self.rows.borrow();
        let actions = self.state.auto_recorder.borrow_mut().tick(
            test_time(),
            std::slice::from_ref(&rows[0].pass),
            self.panel.auto_record_switch.is_active(),
            false,
            25.0,
            default_tune(),
        );
        matches!(actions.first(), Some(Action::StartAutoRecord { .. }))
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn gtk_recording_filters_sync_satellite_rows_and_preserve_independent_alerts() {
    adw::init().expect("GTK");
    let config = Arc::new(ConfigManager::in_memory(&serde_json::json!({})));
    let controls = Controls::new(&config);
    assert!(!controls.panel.auto_record_switch.is_active());
    controls.check_rows(true, false);
    controls.panel.record_protocols[1].set_active(false);
    controls.check_rows(false, false);
    controls.choose(1);
    controls.check_rows(true, false);
    assert!(!controls.starts());
    let bell = controls.rows.borrow()[1].bell_btn.clone().expect("bell");
    bell.set_active(true);
    controls.check_rows(true, true);
    assert!(load_watched_satellites(&config).contains(&METEOR_M2_3_NORAD_ID));
    controls.panel.auto_record_switch.set_active(true);
    assert!(controls.starts());
    drop(controls);

    let reopened = Controls::new(&config);
    assert!(reopened.panel.auto_record_switch.is_active());
    assert!(!reopened.panel.record_protocols[1].is_active());
    reopened.check_rows(true, true);
    reopened.choose(2);
    reopened.panel.record_protocols[1].set_active(true);
    reopened.check_rows(false, true);
    assert!(!reopened.starts());
    reopened.choose(0);
    reopened.check_rows(true, true);
    assert!(RecordingFilters::load(&config).overrides.is_empty());
    assert!(reopened.starts());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn gtk_recording_filters_skip_non_imaging_and_unknown_passes() {
    adw::init().expect("GTK");
    let mut pass = synthetic_meteor_m2_3(test_time(), 0, 600, 55.0);
    for name in ["AO-7 (OSCAR-7)", "Unknown spacecraft"] {
        pass.satellite = name.into();
        assert!(
            PassMenu::attach(&adw::ActionRow::new(), &pass, &RecordingFilters::default()).is_none()
        );
    }
}
