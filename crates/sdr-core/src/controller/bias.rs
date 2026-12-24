//! Antenna power belongs to a receiver. Never infer permission from the
//! previous source, a menu position, or an old live switch notification.

use super::{DEVICE_INDEX, DspState, DspToUi, Source, SourceType, mpsc};
use crate::messages::{AirspyUnit, BiasPreferences, BiasTeeStatus};
use sdr_types::SourceError;

#[derive(Default)]
pub(super) struct Power {
    pub preferences: BiasPreferences,
    generation: u64,
    live_unit: Option<AirspyUnit>,
    airspy_enabled: Option<bool>,
    // RTL GPIO can latch across close. Retain the last acknowledgement
    // for the idle switch, but check the newly opened serial before replay.
    rtl_enabled: Option<bool>,
    rtl_target: Option<String>,
}

impl Power {
    pub fn new() -> Self {
        Self {
            rtl_enabled: Some(false),
            ..Self::default()
        }
    }

    fn select_rtl(&mut self, serial: Option<&str>) -> bool {
        self.rtl_target = serial.filter(|sn| !sn.trim().is_empty()).map(str::to_owned);
        self.rtl_target
            .as_ref()
            .is_some_and(|sn| self.preferences.rtl.contains(sn))
    }

    fn requested(&self, unit: AirspyUnit) -> bool {
        matches!(unit, AirspyUnit::Serial(sn) if sn != 0 && self.preferences.airspy.contains(&sn))
    }

    fn remember_airspy(&mut self, unit: AirspyUnit, enabled: bool) {
        if let AirspyUnit::Serial(sn) = unit {
            if enabled {
                self.preferences.airspy.insert(sn);
            } else {
                self.preferences.airspy.remove(&sn);
            }
        }
    }
}

/// Configure intent before RX. `AirspySource` verifies the board before
/// applying it. A corrupt saved selection must never open a wildcard.
pub(super) fn prepare_airspy(state: &DspState, source: &mut dyn Source) -> Result<(), String> {
    if matches!(
        state.airspy_unit,
        AirspyUnit::Invalid | AirspyUnit::Serial(0)
    ) {
        return Err(
            "Invalid saved Airspy serial. Choose an Airspy Unit or First available.".into(),
        );
    }
    source
        .set_bias_tee(state.bias.requested(state.airspy_unit))
        .map_err(|e| e.to_string())
}

pub(super) fn opened(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) {
    let Some(source) = state.source.as_mut() else {
        return;
    };
    match state.source_type {
        SourceType::Airspy => {
            state.bias.live_unit = Some(state.airspy_unit);
            state.bias.airspy_enabled = Some(state.bias.requested(state.airspy_unit));
        }
        SourceType::RtlSdr => {
            let enabled = state.bias.select_rtl(source.rtl_serial());
            state.bias.rtl_enabled = acknowledge(source.set_bias_tee(enabled), enabled, tx);
        }
        _ => return,
    }
    selection_changed(state, tx);
}

/// Only an explicit source selection or startup restore may acquire
/// a new idle target. Stop retains the identity of the live handle.
pub(super) fn source_selected(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) {
    if state.source_type == SourceType::RtlSdr && state.source.is_none() {
        let target = sdr_source_rtlsdr::idle_bias_target(DEVICE_INDEX);
        state.bias.rtl_enabled = Some(state.bias.select_rtl(target.as_deref()));
    }
    selection_changed(state, tx);
}

pub(super) fn selection_changed(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) {
    // Invalidate commands even if a stop/start selects First available again.
    state.bias.generation = state.bias.generation.wrapping_add(1);
    if state.source.is_none() {
        state.bias.live_unit = None;
    }
    publish(state, tx);
}

fn publish(state: &DspState, tx: &mpsc::Sender<DspToUi>) {
    let power = &state.bias;
    let enabled = match state.source_type {
        SourceType::RtlSdr => power.rtl_enabled,
        SourceType::Airspy if power.live_unit.is_some() => power.airspy_enabled,
        SourceType::Airspy => Some(power.requested(state.airspy_unit)),
        _ => return,
    };
    let _ = tx.send(DspToUi::BiasTeeStatus(BiasTeeStatus {
        generation: power.generation,
        source: state.source_type,
        unit: power.live_unit.unwrap_or(state.airspy_unit),
        live: state.source.is_some(),
        rtl_serial: power.rtl_target.clone(),
        enabled,
    }));
}

fn acknowledge(
    result: Result<(), SourceError>,
    enabled: bool,
    tx: &mpsc::Sender<DspToUi>,
) -> Option<bool> {
    if let Err(error) = result {
        let _ = tx.send(DspToUi::Error(format!(
            "Bias-T change unconfirmed. {error}"
        )));
        return None;
    }
    Some(enabled)
}

fn toggle_rtl(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, enabled: bool) {
    let power = &mut state.bias;
    let result = if let Some(source) = state.source.as_mut() {
        // A live request acts on the held handle. Only remember it when
        // the identity remains unique at the time of the explicit ON.
        if enabled && source.rtl_serial() != power.rtl_target.as_deref() {
            power.rtl_target = None;
        }
        source.set_bias_tee(enabled)
    } else if let Some(expected) = &power.rtl_target {
        sdr_source_rtlsdr::apply_bias_tee_idle(DEVICE_INDEX, expected, enabled)
    } else {
        Err(SourceError::NotRunning)
    };
    if let Some(sn) = &power.rtl_target {
        if !enabled {
            power.preferences.rtl.remove(sn);
        } else if result.is_ok() {
            power.preferences.rtl.insert(sn.clone());
        }
    }
    power.rtl_enabled = acknowledge(result, enabled, tx);
}

fn toggle_airspy(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, enabled: bool) {
    let unit = state.airspy_unit;
    let result = match (state.source.as_mut(), unit) {
        (Some(source), _) if state.bias.live_unit == Some(unit) => source.set_bias_tee(enabled),
        (None, AirspyUnit::Serial(sn)) if sn != 0 => Ok(()),
        _ => {
            let _ = tx.send(DspToUi::Error(
                "Select a specific Airspy or start playback first.".into(),
            ));
            return;
        }
    };
    // OFF revokes future ON even when the current device is unreachable.
    if !enabled || result.is_ok() {
        state.bias.remember_airspy(unit, enabled);
    }
    state.bias.airspy_enabled = acknowledge(result, enabled, tx);
}

pub(super) fn toggle(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    generation: u64,
    enabled: bool,
) {
    if generation == state.bias.generation {
        let previous = state.bias.preferences.clone();
        match state.source_type {
            SourceType::RtlSdr => toggle_rtl(state, tx, enabled),
            SourceType::Airspy => toggle_airspy(state, tx, enabled),
            _ => return,
        }
        if previous != state.bias.preferences {
            let _ = tx.send(DspToUi::BiasPreferencesChanged(
                state.bias.preferences.clone(),
            ));
        }
    } else {
        let _ = tx.send(DspToUi::Error(
            "Receiver changed. Check Bias-T on the selected unit.".into(),
        ));
    }
    publish(state, tx);
}

/// With no unique identity an idle command cannot safely recover the
/// dongle after close. Revoke live-only power while the handle is held.
pub(super) fn release_unidentified_rtl(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) {
    if state.source_type == SourceType::RtlSdr
        && state.bias.rtl_target.is_none()
        && state.bias.rtl_enabled != Some(false)
        && let Some(source) = state.source.as_mut()
    {
        state.bias.rtl_enabled = acknowledge(source.set_bias_tee(false), false, tx);
    }
}

pub(super) fn receiver_label(state: &DspState) -> String {
    if state.source_type != SourceType::Airspy {
        return format!("{:?}", state.source_type);
    }
    match state.bias.live_unit.unwrap_or(state.airspy_unit) {
        AirspyUnit::Serial(sn) => format!("Airspy {sn:016X}"),
        _ => format!(
            "Airspy (First available, session {})",
            state.bias.generation
        ),
    }
}

pub(super) fn stop(source: &mut dyn Source, tx: &mpsc::Sender<DspToUi>, receiver: &str) {
    if let Err(error) = source.stop() {
        tracing::error!(%receiver, %error, "receiver shutdown failed");
        let _ = tx.send(DspToUi::ReceiverReleaseFailed(format!(
            "{receiver} shutdown failed. {error}"
        )));
    }
}
