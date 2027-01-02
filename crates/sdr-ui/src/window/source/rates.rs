//! Keep the rate row's labels, raw Hz mapping and selection together.
//! Programmatic changes can synchronously emit several GTK notifications.

use libadwaita::prelude::*;

use super::{AppState, adw, sidebar::source_panel as panel};
use crate::messages::{DspToUi, RateEditId, SourceSelectionId, SourceType, UiToDsp};

pub(super) fn restore(state: &AppState, row: &adw::ComboRow, device: u32) {
    state.send_dsp(UiToDsp::RestoreSampleRates {
        rtl_hz: rtl_rate(state),
        airspy_hz: panel::load_airspy_rate_hz(&state.config),
    });
    seed(state, row, device);
}

fn rtl_rate(state: &AppState) -> f64 {
    let index = panel::load_source_sample_rate_index(&state.config);
    panel::sample_rates_for_device(panel::DEVICE_RTLSDR)[index as usize]
}

pub(super) fn select_source(state: &AppState, source_type: SourceType) {
    let id = SourceSelectionId(state.source_id.get().0.wrapping_add(1));
    state.source_id.set(id);
    state.rates.pending_hz.set(None);
    state.send_dsp(UiToDsp::SetSourceType { id, source_type });
}

/// Include a saved Mini entry while waiting for the actual firmware table.
pub(super) fn seed(state: &AppState, row: &adw::ComboRow, device: u32) {
    state
        .rates
        .airspy_placeholder
        .set(device == panel::DEVICE_AIRSPY);
    let mut table = panel::sample_rates_for_device(device).to_vec();
    let hz = if device == panel::DEVICE_AIRSPY {
        let saved = f64::from(panel::load_airspy_rate_hz(&state.config));
        if !table.contains(&saved) {
            table.push(saved);
        }
        saved
    } else {
        rtl_rate(state)
    };
    state.rates.refreshing.set(true);
    if device == panel::DEVICE_AIRSPY {
        panel::repopulate_sample_rate_model_from_rates(row, &table);
    } else {
        panel::repopulate_sample_rate_model(row, device);
    }
    state.rates.table.replace(table);
    show_rate(state, row, hz);
    state.rates.refreshing.set(false);
}

fn show_rate(state: &AppState, row: &adw::ComboRow, hz: f64) {
    let index = panel::nearest_rate_index(&state.rates.table.borrow(), hz);
    if let Some(index) = index.and_then(|i| u32::try_from(i).ok()) {
        row.set_selected(index);
    }
}

pub(super) fn edited(state: &AppState, index: u32, device: u32) {
    let rates = &state.rates;
    if rates.refreshing.get() {
        return;
    }
    let Some(&rate_hz) = rates.table.borrow().get(index as usize) else {
        return;
    };
    // Only Airspy edits have an asynchronous reply. An intervening
    // RTL edit must not supersede an outstanding Airspy completion.
    let id = if device == panel::DEVICE_AIRSPY {
        let next = RateEditId(rates.edit_id.get().0.wrapping_add(1));
        rates.edit_id.set(next);
        rates.pending_hz.set(Some(rate_hz));
        next
    } else {
        panel::save_source_sample_rate_index(&state.config, index);
        RateEditId::default()
    };
    state.send_dsp(UiToDsp::SetSampleRate { id, rate_hz });
}

pub(in crate::window) fn handle_event(state: &AppState, row: &adw::ComboRow, msg: DspToUi) {
    match msg {
        DspToUi::SampleRateList {
            source_id,
            rates,
            current_hz,
        } => opened(state, row, source_id, rates, current_hz),
        DspToUi::AirspyRateResult {
            source_id,
            id,
            current_hz,
            accepted,
        } => completed(state, row, source_id, id, current_hz, accepted),
        other => tracing::warn!(
            event = ?std::mem::discriminant(&other),
            "unexpected sample rate event"
        ),
    }
}

fn opened(
    state: &AppState,
    row: &adw::ComboRow,
    source_id: SourceSelectionId,
    table: Vec<f64>,
    current_hz: f64,
) {
    let rates = &state.rates;
    if state.source_id.get() != source_id || table.is_empty() {
        return;
    }
    rates.airspy_placeholder.set(false);
    rates.refreshing.set(true);
    panel::repopulate_sample_rate_model_from_rates(row, &table);
    rates.table.replace(table);
    // An edit can already be queued behind the open.
    show_rate(state, row, rates.pending_hz.get().unwrap_or(current_hz));
    rates.refreshing.set(false);
}

fn completed(
    state: &AppState,
    row: &adw::ComboRow,
    source_id: SourceSelectionId,
    id: RateEditId,
    current_hz: f64,
    accepted: bool,
) {
    let rates = &state.rates;
    if id <= rates.last_reply.get() || id > rates.edit_id.get() {
        return;
    }
    rates.last_reply.set(id);
    // An earlier success still matters if the next edit is refused or
    // the user switched away before its reply reached the main loop.
    if accepted {
        panel::save_airspy_rate_hz(&state.config, current_hz);
    }
    if rates.edit_id.get() != id {
        return;
    }
    if state.source_id.get() != source_id {
        // Switched away and back while stopped. No open event will
        // update the provisional model until the next Play.
        if accepted && rates.airspy_placeholder.get() {
            seed(state, row, panel::DEVICE_AIRSPY);
        }
        return;
    }
    rates.pending_hz.set(None);
    rates.refreshing.set(true);
    show_rate(state, row, current_hz);
    rates.refreshing.set(false);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
