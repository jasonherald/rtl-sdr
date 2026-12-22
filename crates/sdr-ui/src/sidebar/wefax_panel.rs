//! WEFAX auto-catch activity panel. Turn Decode on; the catcher scans and
//! decodes a chart unattended. Standard `AdwPreferencesPage` layout (see
//! `scanner_panel.rs` / `radio_panel.rs` for the idiom this follows —
//! deliberately NOT Orbcomm's `ScrolledWindow` layout, which exists only
//! because that panel hosts a scrolling log).
//!
//! The window wires controls, live schedules and DSP presence events.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::prelude::*;

mod captures;
use captures::Captures;

/// A stable mapping between each picker row and the channel it tunes.
pub(crate) struct ChannelRow {
    pub station: &'static str,
    pub channel: &'static sdr_sat::WefaxChannel,
    pub details: String,
    pub widget: adw::ActionRow,
}

/// Per-panel runtime handles for auto-catch and the station picker.
pub struct WefaxPanelHandles {
    pub enable_switch: gtk4::Switch,
    pub scan_now: gtk4::Button,
    pub station_row: adw::ComboRow,
    pub status_label: gtk4::Label,
    pub next_chart: adw::ActionRow,
    pub(crate) captures: Captures,
    pub(crate) channels: RefCell<Vec<ChannelRow>>,
    /// The station names shown in `station_row`, in row order AFTER the
    /// row-0 "Auto" entry (so row `i` maps to `station_names[i - 1]`).
    /// Captured once when the combo model is populated so
    /// `current_station_choice` resolves the selection against the exact
    /// rows displayed, rather than re-ranking `stations_by_distance` live
    /// (which would desync if the ground-station coordinates changed).
    pub station_names: RefCell<Vec<&'static str>>,
    /// Re-entrancy guard around an ack-driven `set_active` call so the
    /// switch's own `active` notify handler doesn't re-dispatch a
    /// `SetWefaxEnabled`-style message for a state change the wiring
    /// layer just made itself. Mirrors
    /// `OrbcommPanelHandles::suppress_switch_notify`.
    pub suppress_switch_notify: Cell<bool>,
    /// The "Fax stations" group (issue #919): one activatable
    /// `AdwActionRow` per station+channel, populated by the wiring
    /// layer from `sdr_sat::channels_by_distance` once it has the
    /// persisted ground-station coordinates and the tune path. Empty
    /// at construction time, same split as `station_row`'s model.
    pub stations_group: adw::PreferencesGroup,
}

pub struct WefaxPanel {
    pub widget: adw::PreferencesPage,
    pub handles: Rc<WefaxPanelHandles>,
}

/// Build the "Decode" enable row (switch + accessible label) inside its
/// own `PreferencesGroup`. Mirrors `orbcomm_panel::build_enable_group`.
fn build_enable_group() -> (adw::PreferencesGroup, gtk4::Switch) {
    let enable_switch = gtk4::Switch::builder().valign(gtk4::Align::Center).build();
    enable_switch.update_property(&[gtk4::accessible::Property::Label("Enable WEFAX auto-catch")]);
    let enable_row = adw::ActionRow::builder()
        .title("Auto-catch WEFAX")
        .subtitle("Scan receivable stations and decode a chart automatically")
        .build();
    enable_row.add_suffix(&enable_switch);
    // Clicking anywhere on the row toggles the switch, not just the
    // switch itself. Per Task 5 minor / Task 6 fold-in (epic #913).
    enable_row.set_activatable_widget(Some(&enable_switch));
    let enable_group = adw::PreferencesGroup::new();
    enable_group.add(&enable_row);
    (enable_group, enable_switch)
}

/// Build the "Station" group holding the station-selection combo row.
/// The combo's model is populated later (from `stations_by_distance`,
/// "Auto" plus named stations) once the wiring layer has access to the
/// ground-station catalog.
fn build_station_group() -> (adw::PreferencesGroup, adw::ComboRow) {
    let station_group = adw::PreferencesGroup::builder().title("Station").build();
    let station_row = adw::ComboRow::builder().title("Station").build();
    station_group.add(&station_row);
    (station_group, station_row)
}

/// Build the "Fax stations" group. Empty at construction time — rows
/// are added by the wiring layer (`connect_wefax_panel`), which has
/// access to the persisted ground-station coordinates and the tune
/// path that a picked row needs to dispatch. Flat `AdwActionRow`s per
/// the panel-layout convention (no `AdwExpanderRow`).
fn build_fax_stations_group() -> adw::PreferencesGroup {
    adw::PreferencesGroup::builder()
        .title("Fax stations")
        .description("Pick a channel to stay tuned. Times are scheduled in UTC. Reception varies.")
        .build()
}

/// Build the "Status" group holding the catcher state-machine label.
fn build_status_group() -> (adw::PreferencesGroup, gtk4::Label, adw::ActionRow) {
    let status_group = adw::PreferencesGroup::builder().title("Status").build();
    let status_label = gtk4::Label::builder().label("Idle").xalign(0.0).build();
    let status_row = adw::ActionRow::builder().title("State").build();
    status_row.add_suffix(&status_label);
    status_group.add(&status_row);
    let next_chart = adw::ActionRow::builder()
        .title("Next chart")
        .use_markup(false)
        .build();
    status_group.add(&next_chart);
    (status_group, status_label, next_chart)
}

/// Build the WEFAX activity panel: Decode enable switch, station picker,
/// and a status row reflecting the auto-catch state machine.
#[must_use]
pub fn build_wefax_panel() -> WefaxPanel {
    let page = adw::PreferencesPage::new();

    let (enable_group, enable_switch) = build_enable_group();
    page.add(&enable_group);

    let (station_group, station_row) = build_station_group();
    let scan_now = gtk4::Button::builder()
        .label("Scan now")
        .tooltip_text("Remote rtl_tcp tuners cannot confirm hardware tuning. Check the server log if a channel is missing.")
        .valign(gtk4::Align::Center)
        .build();
    let one_chart = adw::ActionRow::builder()
        .title("One chart")
        .subtitle("Scan once, then return to your previous tune")
        .build();
    one_chart.add_suffix(&scan_now);
    one_chart.set_activatable_widget(Some(&scan_now));
    station_group.add(&one_chart);
    page.add(&station_group);

    let (status_group, status_label, next_chart) = build_status_group();
    page.add(&status_group);

    let captures = Captures::build(&page);
    let fax_stations_group = build_fax_stations_group();
    page.add(&fax_stations_group);

    WefaxPanel {
        widget: page,
        handles: Rc::new(WefaxPanelHandles {
            enable_switch,
            scan_now,
            station_row,
            status_label,
            next_chart,
            captures,
            channels: RefCell::new(Vec::new()),
            station_names: RefCell::new(Vec::new()),
            suppress_switch_notify: Cell::new(false),
            stations_group: fax_stations_group,
        }),
    }
}
