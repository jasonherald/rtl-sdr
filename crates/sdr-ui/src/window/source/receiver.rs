//! Receiver identity and antenna power. A device list is display data only.
//! Only an explicit user selection can change the target of the next open.

use gtk4::prelude::*;
use libadwaita::prelude::*;
use sdr_source_airspy::{format_device_serial, parse_device_serial};
use std::num::NonZeroU64;

use super::{AppState, Rc, SidebarPanels, adw, sidebar::source_panel as panel};
use crate::messages::{AirspyUnit, BiasTeeStatus, SourceType, UiToDsp};

fn reset_shared_bias(state: &AppState, overlay: &adw::ToastOverlay) {
    if let Err(error) = panel::clear_legacy_bias(&state.config) {
        tracing::error!(%error, "could not save legacy bias-T reset");
        let toast = crate::viewer::plain_toast(
            "Could not save the old Bias-T reset. Check the shared setting before using an older version.",
        );
        toast.set_timeout(crate::window::TOAST_TIMEOUT_PERSISTENT);
        toast.set_priority(adw::ToastPriority::High);
        overlay.add_toast(toast);
    }
}

pub(super) fn wire(panels: &SidebarPanels, state: &Rc<AppState>, overlay: &adw::ToastOverlay) {
    let unit = &panels.source.airspy_device_row;
    let switch = &panels.source.bias_tee_row;
    switch.set_sensitive(false);
    reset_shared_bias(state, overlay);
    let target = panel::load_airspy_unit(&state.config);
    state.send_dsp(UiToDsp::SetAirspyUnit(target));
    state.send_dsp(UiToDsp::RestoreBiasPreferences(
        panel::load_bias_preferences(&state.config),
    ));
    refresh(state, unit, None);
    if panels.source.device_row.selected() == panel::DEVICE_AIRSPY {
        state.send_dsp(UiToDsp::RefreshAirspyDevices);
    }
    let button = gtk4::Button::builder()
        .icon_name("view-refresh-symbolic")
        .tooltip_text("Refresh Airspy units")
        .valign(gtk4::Align::Center)
        .css_classes(["flat"])
        .build();
    button.update_property(&[gtk4::accessible::Property::Label("Refresh Airspy units")]);
    let scan = Rc::clone(state);
    button.connect_clicked(move |_| scan.send_dsp(UiToDsp::RefreshAirspyDevices));
    unit.add_suffix(&button);

    let selected = Rc::clone(state);
    let bias = switch.downgrade();
    unit.connect_selected_notify(move |row| {
        if !selected.suppress_airspy_unit_notify.get()
            && let Some(bias) = bias.upgrade()
        {
            select(&selected, row, &bias);
        }
    });
    let toggled = Rc::clone(state);
    switch.connect_active_notify(move |row| {
        if let Some(status) = toggled.bias_status.take() {
            row.set_sensitive(false);
            if !row.is_active() {
                revoke(&toggled, &status);
            }
            row.set_subtitle("Waiting for receiver");
            toggled.send_dsp(UiToDsp::SetBiasTee {
                receiver: status,
                enabled: row.is_active(),
            });
        }
    });
}

/// Revoke synchronously so even a disconnected DSP or a timeout during
/// quit cannot leave an old grant in the config waiting for an event.
fn revoke(state: &AppState, status: &BiasTeeStatus) {
    let mut prefs = panel::load_bias_preferences(&state.config);
    if prefs.revoke(status) {
        panel::save_bias_preferences(&state.config, &prefs);
    }
}

pub(super) fn invalidate(state: &AppState, switch: &adw::SwitchRow) {
    state.bias_status.set(None);
    switch.set_sensitive(false);
    switch.set_active(false);
    switch.set_subtitle("Checking receiver");
}

fn select(state: &AppState, row: &adw::ComboRow, switch: &adw::SwitchRow) {
    let Some(model) = row
        .model()
        .and_then(|m| m.downcast::<gtk4::StringList>().ok())
    else {
        return;
    };
    let serial = if row.selected() == panel::AIRSPY_FIRST_AVAILABLE_INDEX {
        None
    } else {
        let Some(sn) = model
            .string(row.selected())
            .and_then(|s| parse_device_serial(&s))
        else {
            return;
        };
        Some(sn)
    };
    invalidate(state, switch);
    panel::save_airspy_serial(&state.config, serial);
    state.send_dsp(UiToDsp::SetAirspyUnit(
        serial.map_or(AirspyUnit::FirstAvailable, AirspyUnit::Serial),
    ));

    // Remove the old unavailable/invalid placeholder once the user chooses
    // a different target. It must never become a selectable wildcard.
    let last = model.n_items().saturating_sub(1);
    if last >= panel::AIRSPY_FIRST_SERIAL_INDEX
        && model
            .string(last)
            .is_some_and(|s| parse_device_serial(&s).is_none())
    {
        state.suppress_airspy_unit_notify.set(true);
        model.remove(last);
        state.suppress_airspy_unit_notify.set(false);
    }
    row.set_subtitle("Select the receiver to open on Play");
}

fn choices(target: AirspyUnit, scan: Option<&[u64]>) -> (Vec<String>, u32, &'static str) {
    let serials = scan.unwrap_or_default();
    let mut labels = vec![panel::AIRSPY_FIRST_AVAILABLE_LABEL.to_owned()];
    let mut selected = None;
    let mut counts = std::collections::HashMap::<u64, usize>::new();
    for &sn in serials {
        *counts.entry(sn).or_default() += 1;
    }
    for &sn in serials {
        // A unit that reports no serial, or one that another unit reports
        // too, cannot be selected by it.
        let Some(unit) = NonZeroU64::new(sn).filter(|_| counts.get(&sn) == Some(&1)) else {
            continue;
        };
        if target == AirspyUnit::Serial(unit) {
            selected = Some(labels.len());
        }
        labels.push(format_device_serial(sn));
    }
    let mut hint = if scan.is_none() {
        "Device list unavailable. Refresh to try again."
    } else if labels.len() != serials.len() + 1 {
        "Ambiguous or invalid serials omitted. Check USB devices."
    } else {
        "Select the receiver to open on Play"
    };
    let index = match target {
        AirspyUnit::FirstAvailable => 0,
        AirspyUnit::Invalid => {
            hint = "Choose a unit or First available to replace the invalid serial.";
            labels.push("Invalid saved serial".into());
            labels.len() - 1
        }
        AirspyUnit::Serial(sn) => selected.unwrap_or_else(|| {
            hint = "Reconnect and refresh, or explicitly choose a different unit.";
            let reason = if serials.contains(&sn.get()) {
                "ambiguous"
            } else {
                "unavailable"
            };
            labels.push(format!("{} ({reason})", format_device_serial(sn.get())));
            labels.len() - 1
        }),
    };
    (
        labels,
        u32::try_from(index).unwrap_or(gtk4::INVALID_LIST_POSITION),
        hint,
    )
}

pub(in crate::window) fn refresh(state: &AppState, row: &adw::ComboRow, scan: Option<&[u64]>) {
    let Some(model) = row
        .model()
        .and_then(|m| m.downcast::<gtk4::StringList>().ok())
    else {
        return;
    };
    let (labels, index, hint) = choices(panel::load_airspy_unit(&state.config), scan);
    let labels: Vec<_> = labels.iter().map(String::as_str).collect();
    state.suppress_airspy_unit_notify.set(true);
    model.splice(0, model.n_items(), &labels);
    row.set_selected(index);
    row.set_subtitle(hint);
    state.suppress_airspy_unit_notify.set(false);
}

fn switch_presentation(status: &BiasTeeStatus) -> (bool, &'static str) {
    match (status.source, status.unit, status.live, status.enabled) {
        (SourceType::Airspy, AirspyUnit::Invalid, _, _) => (false, "Choose an Airspy Unit first"),
        (SourceType::Airspy, AirspyUnit::FirstAvailable, false, _) => {
            (false, "Start playback to enable for this session")
        }
        (SourceType::RtlSdr, _, false, _) if status.rtl_serial.is_none() => (
            false,
            "Power unknown. Start playback to check this RTL-SDR.",
        ),
        (_, _, _, None) => (true, "Power unconfirmed. Switch off to retry."),
        (SourceType::Airspy, _, false, _) => (true, "Apply on Play after verifying this Airspy"),
        (SourceType::Airspy, AirspyUnit::FirstAvailable, true, _) => {
            (true, "Only for the current playback session")
        }
        (SourceType::Airspy, _, true, _) => {
            (true, "Remember for this Airspy and switch off on Stop")
        }
        (SourceType::RtlSdr, _, false, Some(false)) => (
            true,
            "Saved OFF. Power may still be on. Press Play to apply.",
        ),
        (SourceType::RtlSdr, _, false, Some(true)) => (true, "Saved ON. Play or toggle to apply."),
        (SourceType::RtlSdr, _, true, _) if status.rtl_serial.is_none() => (
            true,
            "No unique serial. Power applies only during playback.",
        ),
        _ => (true, "Power an inline LNA over the antenna coax"),
    }
}

pub(in crate::window) fn show_status(
    state: &AppState,
    unit: &adw::ComboRow,
    switch: &adw::SwitchRow,
    status: &BiasTeeStatus,
) {
    let device = panel::load_source_device_index(&state.config);
    if !matches!(
        (device, status.source),
        (panel::DEVICE_AIRSPY, SourceType::Airspy) | (panel::DEVICE_RTLSDR, SourceType::RtlSdr)
    ) {
        return;
    }
    let airspy = status.source == SourceType::Airspy;
    unit.set_sensitive(!(airspy && status.live));
    if airspy && status.unit != panel::load_airspy_unit(&state.config) {
        invalidate(state, switch);
        switch.set_subtitle("Stop playback to change the active Airspy");
        return;
    }
    let (sensitive, hint) = switch_presentation(status);
    state.bias_status.set(None);
    // For an unconfirmed write the next action must be OFF.
    switch.set_active(status.enabled.unwrap_or(true));
    switch.set_subtitle(hint);
    switch.set_sensitive(sensitive);
    state.bias_status.set(sensitive.then(|| status.clone()));
}

#[cfg(test)]
mod tests;
