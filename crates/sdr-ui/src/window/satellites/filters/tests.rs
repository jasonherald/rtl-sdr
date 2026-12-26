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

/// The production pass list uses the current clock and rejects stale TLEs.
/// Refresh just the epoch and checksum of the ISS fixture in sdr-sat.
fn cached_iss(dir: &std::path::Path) -> Arc<sdr_sat::TleCache> {
    let cache = sdr_sat::TleCache::with_dir(dir.to_path_buf());
    let now = jiff::Timestamp::now();
    let epoch = now.strftime("%y%j");
    let first = format!("1 25544U 98067A   {epoch}.00000000  .00002728  00000-0  61021-4 0  999");
    let checksum = first
        .chars()
        .map(|c| match c {
            '-' => 1,
            _ => c.to_digit(10).unwrap_or_default(),
        })
        .sum::<u32>()
        % 10;
    let second = "2 25544  51.6442 211.4001 0001234  92.7501 270.5089 15.49538275234275";
    std::fs::write(
        cache.cache_path(sdr_sat::ISS_NORAD_ID),
        format!("{first}{checksum}\n{second}\n"),
    )
    .expect("seed private TLE cache");
    Arc::new(cache)
}

fn check_recomputed_iss(controls: &Controls, recompute: &dyn Fn(), included: bool) {
    let old = controls.rows.borrow()[0].row.clone();
    recompute();
    assert!(old.parent().is_none(), "old pass row was removed");
    let rows = controls.rows.borrow();
    assert!(!rows.is_empty(), "expected predicted ISS passes");
    for entry in rows.iter() {
        let menu = entry.recording.as_ref().expect("recording menu");
        assert_eq!(menu.id, sdr_sat::ISS_NORAD_ID);
        let icon = if included {
            "view-reveal-symbolic"
        } else {
            "view-conceal-symbolic"
        };
        assert_eq!(menu.button.icon_name().as_deref(), Some(icon));
        let subtitle = entry.row.subtitle().expect("predicted geometry");
        assert!(subtitle.contains("max el"));
        assert_eq!(subtitle.contains("Excluded from auto-record"), !included);
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn gtk_recording_filters_rebuild_predicted_rows_with_active_menus() {
    use crate::window::{TuneFn, satellites::passes::build_recompute};

    adw::init().expect("GTK");
    let dir = tempfile::tempdir().expect("private TLE cache");
    let config = Arc::new(ConfigManager::in_memory(&serde_json::json!({})));
    let controls = Controls::new(&config);
    let tune: Rc<TuneFn> = Rc::new(|_, _, _| unreachable!("filters must not tune"));
    let recompute = build_recompute(
        Some(&cached_iss(dir.path())),
        &controls.panel.downgrade(),
        &controls.rows,
        &tune,
        &Rc::default(),
        &config,
    );

    controls.panel.record_protocols[2].set_active(false);
    check_recomputed_iss(&controls, &*recompute, false);
    controls.choose(1);
    check_recomputed_iss(&controls, &*recompute, true);
    controls.choose(0);
    check_recomputed_iss(&controls, &*recompute, false);
}
