use super::*;
use crate::sidebar::SidebarPanels;
use sdr_config::ConfigManager;
use std::rc::Rc;
use std::sync::{Arc, mpsc};

const R2: [f64; 2] = [10_000_000.0, 2_500_000.0];
const MINI: [f64; 3] = [6_000_000.0, 3_000_000.0, 12_000_000.0];

fn settings() -> Arc<ConfigManager> {
    let config = Arc::new(ConfigManager::in_memory(&serde_json::json!({})));
    panel::save_source_device_index(&config, panel::DEVICE_AIRSPY);
    config
}

#[test]
fn airspy_migration_flags_ambiguous_legacy_indices_only_once() {
    for (index, hz) in [
        (0, 2_500_000),
        (1, 10_000_000),
        (2, 2_500_000),
        (77, 2_500_000),
    ] {
        let config = settings();
        panel::save_source_sample_rate_index(&config, index);
        assert!(panel::migrate_airspy_rate(&config));
        assert_eq!(panel::load_airspy_rate_hz(&config), hz);
        panel::save_source_sample_rate_index(&config, 1);
        assert!(!panel::migrate_airspy_rate(&config));
        assert_eq!(panel::load_airspy_rate_hz(&config), hz);
    }
    let config = settings();
    panel::save_source_device_index(&config, panel::DEVICE_RTLSDR);
    panel::save_source_sample_rate_index(&config, 1);
    assert!(!panel::migrate_airspy_rate(&config));
    assert_eq!(panel::load_airspy_rate_hz(&config), 2_500_000);
    panel::save_airspy_rate_hz(&config, 12_000_000.0);
    assert_eq!(panel::load_source_sample_rate_index(&config), 1);
    assert_eq!(panel::load_airspy_rate_hz(&config), 12_000_000);
}

struct Panel {
    state: Rc<AppState>,
    panels: SidebarPanels,
    rx: mpsc::Receiver<UiToDsp>,
}

impl Panel {
    fn new(config: &Arc<ConfigManager>, expected_hz: u32) -> Self {
        let (tx, rx) = mpsc::channel();
        let state = AppState::new_shared(tx, config.clone());
        let panels = crate::sidebar::build_panels();
        crate::window::connect_source_panel(
            &panels,
            &state,
            &adw::ToastOverlay::new(),
            Rc::default(),
            config,
            &Rc::default(),
        );
        let commands = rx.try_iter().collect::<Vec<_>>();
        assert!(commands.iter().any(|m| matches!(m, UiToDsp::RestoreSampleRates {airspy_hz, ..} if *airspy_hz == expected_hz)));
        assert!(
            !commands
                .iter()
                .any(|m| matches!(m, UiToDsp::SetSampleRate { .. }))
        );
        Self { state, panels, rx }
    }

    fn row(&self) -> &adw::ComboRow {
        &self.panels.source.sample_rate_row
    }

    fn source(&self) -> SourceSelectionId {
        self.state.rates.source_id.get()
    }

    fn switch(&self, device: u32) -> SourceSelectionId {
        self.panels.source.device_row.set_selected(device);
        let mut ids = vec![];
        for cmd in self.rx.try_iter() {
            assert!(
                !matches!(cmd, UiToDsp::SetSampleRate { .. }),
                "extra setter"
            );
            if let UiToDsp::SetSourceType { id, .. } = cmd {
                ids.push(id);
            }
        }
        assert_eq!(ids, [self.source()]);
        self.source()
    }

    fn edit(&self, index: u32, hz: f64) -> RateEditId {
        self.row().set_selected(index);
        let (id, rate_hz) = self
            .rx
            .try_recv()
            .ok()
            .and_then(|cmd| match cmd {
                UiToDsp::SetSampleRate { id, rate_hz } => Some((id, rate_hz)),
                _ => None,
            })
            .expect("one user rate edit");
        assert_eq!(rate_hz, hz);
        assert!(self.rx.try_recv().is_err());
        id
    }

    fn check(&self, index: u32, rates: &[f64]) {
        assert_eq!(self.row().selected(), index);
        assert_eq!(*self.state.rates.table.borrow(), rates);
        assert!(self.rx.try_recv().is_err(), "model update issued a command");
    }
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn airspy_reversed_r2_and_third_mini_rate_reopen_by_hz() {
    adw::init().unwrap();
    let config = settings();
    panel::save_source_sample_rate_index(&config, 0);
    for _ in 0..2 {
        let ui = Panel::new(&config, 2_500_000);
        opened(&ui.state, ui.row(), ui.source(), R2.to_vec(), R2[1]);
        ui.check(1, &R2);
        assert_eq!(panel::load_airspy_rate_hz(&config), 2_500_000);
    }
    let ui = Panel::new(&config, 2_500_000);
    opened(&ui.state, ui.row(), ui.source(), MINI.to_vec(), MINI[1]);
    ui.check(1, &MINI);
    assert_eq!(panel::load_airspy_rate_hz(&config), 2_500_000);
    let id = ui.edit(2, MINI[2]);
    assert_eq!(panel::load_airspy_rate_hz(&config), 2_500_000);
    completed(&ui.state, ui.row(), ui.source(), id, MINI[2], true);
    for _ in 0..2 {
        let ui = Panel::new(&config, 12_000_000);
        assert_eq!(ui.row().selected(), 2);
        opened(&ui.state, ui.row(), ui.source(), MINI.to_vec(), MINI[2]);
        ui.check(2, &MINI);
    }
    assert_eq!(panel::load_source_sample_rate_index(&config), 0);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn airspy_only_the_active_source_can_replace_the_rate_table() {
    adw::init().unwrap();
    let config = settings();
    let ui = Panel::new(&config, 2_500_000);
    let old = ui.source();
    let rtl = ui.switch(panel::DEVICE_RTLSDR);
    opened(&ui.state, ui.row(), old, MINI.to_vec(), MINI[2]);
    ui.check(
        panel::DEFAULT_SAMPLE_RATE_INDEX,
        panel::sample_rates_for_device(panel::DEVICE_RTLSDR),
    );
    ui.edit(1, 1_024_000.0);
    let current = ui.switch(panel::DEVICE_AIRSPY);
    opened(&ui.state, ui.row(), current, MINI.to_vec(), MINI[1]);
    opened(&ui.state, ui.row(), rtl, vec![1_024_000.0], 1_024_000.0);
    opened(&ui.state, ui.row(), old, R2.to_vec(), R2[0]);
    ui.check(1, &MINI);
    assert_eq!(panel::load_source_sample_rate_index(&config), 1);
    assert_eq!(panel::load_airspy_rate_hz(&config), 2_500_000);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn airspy_refusal_rolls_back_only_the_latest_edit_without_echo() {
    adw::init().unwrap();
    let config = settings();
    let ui = Panel::new(&config, 2_500_000);
    let first = ui.edit(1, R2[0]);
    opened(&ui.state, ui.row(), ui.source(), MINI.to_vec(), MINI[1]);
    ui.check(2, &MINI);
    let second = ui.edit(0, MINI[0]);
    completed(&ui.state, ui.row(), ui.source(), first, MINI[2], true);
    ui.check(0, &MINI);
    completed(&ui.state, ui.row(), ui.source(), second, MINI[2], false);
    ui.check(2, &MINI);
    assert_eq!(panel::load_airspy_rate_hz(&config), 12_000_000);
    let third = ui.edit(1, MINI[1]);
    let last = ui.edit(0, MINI[0]);
    completed(&ui.state, ui.row(), ui.source(), last, MINI[0], true);
    completed(&ui.state, ui.row(), ui.source(), third, MINI[1], true);
    ui.check(0, &MINI);
    assert_eq!(panel::load_airspy_rate_hz(&config), 6_000_000);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn airspy_delayed_acceptance_updates_only_a_provisional_menu_on_return() {
    adw::init().unwrap();
    let config = settings();
    let ui = Panel::new(&config, 2_500_000);
    let old = ui.source();
    let edit = ui.edit(1, R2[0]);
    ui.switch(panel::DEVICE_RTLSDR);
    ui.edit(1, 1_024_000.0);
    ui.switch(panel::DEVICE_AIRSPY);
    handle_event(
        &ui.state,
        ui.row(),
        DspToUi::AirspyRateResult {
            source_id: old,
            id: edit,
            current_hz: R2[0],
            accepted: true,
        },
    );
    ui.check(1, sdr_source_airspy::DEFAULT_SAMPLE_RATES);
    assert_eq!(panel::load_source_sample_rate_index(&config), 1);
    let old = ui.source();
    let edit = ui.edit(0, R2[1]);
    ui.switch(panel::DEVICE_RTLSDR);
    let current = ui.switch(panel::DEVICE_AIRSPY);
    handle_event(
        &ui.state,
        ui.row(),
        DspToUi::SampleRateList {
            source_id: current,
            rates: MINI.to_vec(),
            current_hz: MINI[1],
        },
    );
    completed(&ui.state, ui.row(), old, edit, R2[1], true);
    ui.check(1, &MINI);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn airspy_reversed_legacy_index_can_be_corrected_once_and_survives_reopen() {
    adw::init().unwrap();
    let config = settings();
    // Legacy 1 is both the high startup entry and the low firmware entry.
    panel::save_source_sample_rate_index(&config, 1);
    assert!(panel::migrate_airspy_rate(&config));
    let ui = Panel::new(&config, 10_000_000);
    opened(&ui.state, ui.row(), ui.source(), R2.to_vec(), R2[0]);
    ui.check(0, &R2);
    let id = ui.edit(1, R2[1]);
    completed(&ui.state, ui.row(), ui.source(), id, R2[1], true);
    assert!(!panel::migrate_airspy_rate(&config));
    let ui = Panel::new(&config, 2_500_000);
    opened(&ui.state, ui.row(), ui.source(), R2.to_vec(), R2[1]);
    ui.check(1, &R2);
}
