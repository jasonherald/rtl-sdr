//! Recording preferences are independent of pass notifications and manual tuning.
//! Each NORAD ID has one radio action shared by all its upcoming pass rows.

use std::{cell::RefCell, rc::Rc};

use gtk4::{gio, glib, prelude::*};
use libadwaita::{self as adw, prelude::*};
use sdr_sat::{ImagingProtocol, Pass};

use super::passes::DisplayedPass;
use crate::sidebar::satellites_panel::{
    SatellitesPanel,
    filters::{PROTOCOLS, RecordingFilters},
    tune_target_for_pass,
};
use crate::state::AppState;

type Rows = Rc<RefCell<Vec<DisplayedPass>>>;

const INHERIT: &str = "default";
const INCLUDE: &str = "include";
const EXCLUDE: &str = "exclude";

pub(super) fn wire(panel: &SatellitesPanel, state: &Rc<AppState>, rows: &Rows) {
    let filters = RecordingFilters::load(&state.config);
    for ((protocol, _), button) in PROTOCOLS.into_iter().zip(&panel.record_protocols) {
        button.set_active(filters.protocols.contains(&protocol));
        let state = Rc::downgrade(state);
        let rows = Rc::downgrade(rows);
        button.connect_toggled(move |button| {
            let Some(state) = state.upgrade() else { return };
            let mut filters = state.auto_recorder.borrow().filters.clone();
            filters.protocols.retain(|p| *p != protocol);
            if button.is_active() {
                filters.protocols.push(protocol);
            }
            filters.save_protocols(&state.config);
            apply(&state, rows.upgrade(), &filters);
        });
    }

    let actions = gio::SimpleActionGroup::new();
    for sat in sdr_sat::KNOWN_SATELLITES
        .iter()
        .filter(|s| s.imaging_protocol.is_some())
    {
        let id = sat.norad_id;
        let initial = match filters.overrides.get(&id) {
            None => INHERIT,
            Some(true) => INCLUDE,
            Some(false) => EXCLUDE,
        };
        let action = override_action(state, rows, id, initial);
        actions.add_action(&action);
    }
    panel
        .passes_group
        .insert_action_group("recording", Some(&actions));
    state.auto_recorder.borrow_mut().filters = filters;
}

fn override_action(state: &Rc<AppState>, rows: &Rows, id: u32, initial: &str) -> gio::SimpleAction {
    let action = gio::SimpleAction::new_stateful(
        &format!("sat-{id}"),
        Some(glib::VariantTy::STRING),
        &initial.to_variant(),
    );
    let state = Rc::downgrade(state);
    let rows = Rc::downgrade(rows);
    action.connect_change_state(move |action, value| {
        let (Some(state), Some(value)) = (state.upgrade(), value) else {
            return;
        };
        let mut filters = state.auto_recorder.borrow().filters.clone();
        match value.str() {
            Some(INHERIT) => filters.overrides.remove(&id),
            Some(INCLUDE) => filters.overrides.insert(id, true),
            Some(EXCLUDE) => filters.overrides.insert(id, false),
            _ => return,
        };
        filters.save_overrides(&state.config);
        apply(&state, rows.upgrade(), &filters);
        action.set_state(value);
    });
    action
}

fn apply(state: &AppState, rows: Option<Rows>, filters: &RecordingFilters) {
    // Release the recorder borrow before notifying any GTK observers.
    state.auto_recorder.borrow_mut().filters = filters.clone();
    let Some(rows) = rows else { return };
    for entry in rows.borrow().iter() {
        if let Some(control) = &entry.recording {
            control.refresh(&entry.row, &entry.pass, filters);
        }
    }
}

pub(super) struct PassMenu {
    id: u32,
    protocol: ImagingProtocol,
    // Keep tuning overrides and TLE warnings exactly as the row was built.
    subtitle: glib::GString,
    button: gtk4::MenuButton,
}

impl PassMenu {
    pub(super) fn attach(
        row: &adw::ActionRow,
        pass: &Pass,
        filters: &RecordingFilters,
    ) -> Option<Self> {
        let (_, _, _, Some(protocol), id) = tune_target_for_pass(pass)? else {
            return None;
        };
        let choices = gio::Menu::new();
        for (label, value) in [
            ("Use protocol setting", INHERIT),
            ("Include satellite", INCLUDE),
            ("Exclude satellite", EXCLUDE),
        ] {
            choices.append(Some(label), Some(&format!("recording.sat-{id}::{value}")));
        }
        let menu = gio::Menu::new();
        menu.append_section(Some(&format!("Auto-record {}", pass.satellite)), &choices);
        let button = gtk4::MenuButton::builder()
            .menu_model(&menu)
            .valign(gtk4::Align::Center)
            .css_classes(["flat"])
            .build();
        row.add_suffix(&button);
        let control = Self {
            id,
            protocol,
            subtitle: row.subtitle().unwrap_or_default(),
            button,
        };
        control.refresh(row, pass, filters);
        Some(control)
    }

    fn refresh(&self, row: &adw::ActionRow, pass: &Pass, filters: &RecordingFilters) {
        let included = filters.allows(self.id, self.protocol);
        let (icon, choice) = if included {
            ("view-reveal-symbolic", "Included")
        } else {
            ("view-conceal-symbolic", "Excluded")
        };
        let source = if filters.overrides.contains_key(&self.id) {
            "satellite override"
        } else {
            "protocol setting"
        };
        let label = format!("Auto-record {} — {choice} by {source}", pass.satellite);
        self.button.set_icon_name(icon);
        self.button.set_tooltip_text(Some(&label));
        self.button
            .update_property(&[gtk4::accessible::Property::Label(&label)]);
        if included {
            row.set_subtitle(&self.subtitle);
        } else {
            row.set_subtitle(&format!("Excluded from auto-record\n{}", self.subtitle));
        }
    }
}

#[cfg(test)]
mod tests;
