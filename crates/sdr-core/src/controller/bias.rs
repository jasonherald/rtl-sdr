//! Antenna power belongs to a receiver. Never infer permission from the
//! previous source, a menu position, or an old live switch notification.

use super::source::{log, reason};
use super::{DEVICE_INDEX, DspState, DspToUi, Source, SourceType, mpsc};
use crate::messages::{AirspyUnit, BiasPreferences, BiasTeeStatus, ShutdownReport};
use sdr_types::{PowerState, SourceError};

mod lost;
pub(super) use lost::{Lost, lost_told, opening, report_if_lost, stop_after};

#[derive(Default)]
pub(super) struct Power {
    pub preferences: BiasPreferences,
    // Keep distinct release warnings through quit even if GTK has stopped
    // draining events. A later successful stop can be a different device.
    release_failures: std::collections::BTreeSet<String>,
    generation: u64,
    live_unit: Option<AirspyUnit>,
    airspy_enabled: Option<bool>,
    // RTL GPIO can latch across close. Retain the last acknowledgement
    // for the idle switch, but check the newly opened serial before replay.
    rtl_enabled: Option<bool>,
    rtl_target: Option<String>,
    /// The user has been told that this session lost its receiver.
    lost_reported: bool,
}

impl Power {
    pub fn new() -> Self {
        Self {
            rtl_enabled: Some(false),
            ..Self::default()
        }
    }

    pub fn take_shutdown_report(&mut self) -> ShutdownReport {
        ShutdownReport {
            airspy_rate_hz: None,
            airspy_gain: None,
            preferences: std::mem::take(&mut self.preferences),
            release_failures: std::mem::take(&mut self.release_failures),
        }
    }

    pub fn report_release_failure(
        &mut self,
        tx: &mpsc::Sender<DspToUi>,
        receiver: &str,
        error: &str,
    ) {
        self.warn(tx, format!("{receiver} shutdown failed. {error}"));
    }

    fn warn(&mut self, tx: &mpsc::Sender<DspToUi>, message: String) {
        tracing::error!(%message);
        self.release_failures.insert(message.clone());
        let _ = tx.send(DspToUi::ReceiverReleaseFailed(message));
    }

    fn select_rtl(&mut self, serial: Option<&str>) -> bool {
        self.rtl_target = serial.filter(|sn| !sn.trim().is_empty()).map(str::to_owned);
        self.rtl_target
            .as_ref()
            .is_some_and(|sn| self.preferences.rtl.contains(sn))
    }

    fn requested(&self, unit: AirspyUnit) -> bool {
        matches!(unit, AirspyUnit::Serial(sn) if self.preferences.airspy.contains(&sn))
    }
}

/// Configure intent before RX. `AirspySource` verifies the board before
/// applying it. A corrupt saved selection must never open a wildcard.
pub(super) fn prepare_airspy(state: &DspState, source: &mut dyn Source) -> Result<(), String> {
    if state.airspy.unit == AirspyUnit::Invalid {
        return Err(
            "Invalid saved Airspy serial. Choose an Airspy Unit or First available.".into(),
        );
    }
    source
        .set_bias_tee(state.bias.requested(state.airspy.unit))
        .map_err(|e| e.to_string())
}

pub(super) fn opened(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) {
    let Some(source) = state.source.as_mut() else {
        return;
    };
    match state.source_type {
        SourceType::Airspy => {
            state.bias.live_unit = Some(state.airspy.unit);
            state.bias.airspy_enabled = Some(state.bias.requested(state.airspy.unit));
        }
        SourceType::RtlSdr => {
            let enabled = state.bias.select_rtl(source.rtl_serial());
            let result = source.set_bias_tee(enabled);
            state.bias.rtl_enabled = answered(state, tx, result, enabled);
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

/// Antenna power as the switch shows it. `None` is unknown. The other
/// sources have none to switch.
pub(super) fn antenna_power(state: &DspState) -> Option<bool> {
    let power = &state.bias;
    match state.source_type {
        SourceType::RtlSdr => power.rtl_enabled,
        SourceType::Airspy if power.live_unit.is_some() => power.airspy_enabled,
        SourceType::Airspy => Some(power.requested(state.airspy.unit)),
        _ => Some(false),
    }
}

fn publish(state: &DspState, tx: &mpsc::Sender<DspToUi>) {
    if !matches!(state.source_type, SourceType::RtlSdr | SourceType::Airspy) {
        return;
    }
    let power = &state.bias;
    let _ = tx.send(DspToUi::BiasTeeStatus(BiasTeeStatus {
        generation: power.generation,
        source: state.source_type,
        unit: power.live_unit.unwrap_or(state.airspy.unit),
        live: state.source.is_some(),
        rtl_serial: power.rtl_target.clone(),
        enabled: antenna_power(state),
    }));
}

/// What the switch shows after a request to the receiver in use. One that
/// lost the connection leaves power unknown, and the user is told of that
/// and not of the request.
fn answered(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    result: Result<(), SourceError>,
    enabled: bool,
) -> Option<bool> {
    let Err(error @ SourceError::Disconnected { .. }) = &result else {
        return acknowledge(result, enabled, tx);
    };
    match state.source_type {
        SourceType::Airspy => state.bias.airspy_enabled = None,
        _ => state.bias.rtl_enabled = None,
    }
    report_if_lost(state, tx, error);
    None
}

fn acknowledge(
    result: Result<(), SourceError>,
    enabled: bool,
    tx: &mpsc::Sender<DspToUi>,
) -> Option<bool> {
    match result {
        Ok(()) => Some(enabled),
        // The receiver confirmed OFF after the failure. Its own account
        // says so, and the switch may show off.
        Err(
            error @ SourceError::AntennaPower {
                state: PowerState::Off,
                ..
            },
        ) => {
            let _ = tx.send(DspToUi::Error(error.to_string()));
            Some(false)
        }
        Err(error) => {
            let _ = tx.send(DspToUi::Error(format!(
                "Bias-T change unconfirmed. {}",
                reason(&error)
            )));
            None
        }
    }
}

/// Returns whether the receiver took the request.
fn toggle_rtl(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, enabled: bool) -> bool {
    let power = &mut state.bias;
    let result = if let Some(source) = state.source.as_mut() {
        // A live request acts on the held handle. Only remember it when
        // the identity remains unique at the time of the explicit ON.
        if enabled
            && source.rtl_serial() != power.rtl_target.as_deref()
            && let Some(sn) = power.rtl_target.take()
        {
            power.preferences.rtl.remove(&sn);
        }
        source.set_bias_tee(enabled)
    } else if let Some(expected) = &power.rtl_target {
        sdr_source_rtlsdr::apply_bias_tee_idle(DEVICE_INDEX, expected, enabled)
    } else {
        Err(SourceError::NotRunning)
    };
    if enabled
        && result.is_ok()
        && let Some(sn) = &power.rtl_target
    {
        power.preferences.rtl.insert(sn.clone());
    }
    if !enabled
        && let Err(error) = &result
        && !matches!(error, SourceError::Disconnected { .. })
    {
        let sn = power.rtl_target.as_deref().unwrap_or("unknown serial");
        power.warn(
            tx,
            format!(
                "RTL-SDR {sn} may still be powered. Bias-T OFF unconfirmed. {}",
                reason(error)
            ),
        );
        power.rtl_enabled = None;
        return false;
    }
    let taken = result.is_ok();
    state.bias.rtl_enabled = answered(state, tx, result, enabled);
    taken
}

/// Returns whether the receiver took the request. With none open, whether it
/// is kept for the next open.
fn toggle_airspy(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, enabled: bool) -> bool {
    let unit = state.airspy.unit;
    let result = match (state.source.as_mut(), unit) {
        (Some(source), _) if state.bias.live_unit == Some(unit) => source.set_bias_tee(enabled),
        (None, AirspyUnit::Serial(_)) => Ok(()),
        _ => {
            let _ = tx.send(DspToUi::Error(
                "Select a specific Airspy or start playback first.".into(),
            ));
            return false;
        }
    };
    if enabled
        && result.is_ok()
        && let AirspyUnit::Serial(sn) = unit
    {
        state.bias.preferences.airspy.insert(sn);
    }
    let taken = result.is_ok();
    state.bias.airspy_enabled = answered(state, tx, result, enabled);
    taken
}

fn matches_session(state: &DspState, receiver: &BiasTeeStatus) -> bool {
    if receiver.generation != state.bias.generation
        || receiver.source != state.source_type
        || receiver.live != state.source.is_some()
    {
        return false;
    }
    match state.source_type {
        SourceType::Airspy => receiver.unit == state.bias.live_unit.unwrap_or(state.airspy.unit),
        SourceType::RtlSdr => receiver.rtl_serial == state.bias.rtl_target,
        _ => false,
    }
}

pub(super) fn toggle(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    receiver: &BiasTeeStatus,
    enabled: bool,
) {
    let asked = log::ask(state);
    let previous = state.bias.preferences.clone();
    // Intent follows the displayed serial. Only the matching session may
    // receive a hardware command, even if it uses the same serial again.
    if !enabled {
        state.bias.preferences.revoke(receiver);
    }
    if state.source.is_none() {
        // An edit without a session is a report of its own.
        opening(state);
    }
    let mut taken = None;
    if matches_session(state, receiver) {
        taken = match state.source_type {
            SourceType::RtlSdr => Some(toggle_rtl(state, tx, enabled)),
            SourceType::Airspy => Some(toggle_airspy(state, tx, enabled)),
            _ => return,
        };
    } else if !enabled
        && receiver.source == SourceType::RtlSdr
        && let Some(sn) = &receiver.rtl_serial
    {
        // A named dongle may keep its GPIO latched across Stop. Never
        // reopen a stale target just to retry the rejected hardware edit.
        if state.source_type == SourceType::RtlSdr
            && state.source.is_none()
            && state.bias.rtl_target.as_ref() == Some(sn)
        {
            state.bias.rtl_enabled = None;
        }
        state.bias.warn(tx, format!(
            "RTL-SDR {sn} may still be powered. The session changed before Bias-T OFF. Check the receiver and retry OFF."
        ));
    } else {
        let _ = tx.send(DspToUi::Error(
            "Receiver changed. Check Bias-T on the selected unit.".into(),
        ));
    }
    log_answer(state, asked, enabled, taken);
    if previous != state.bias.preferences {
        let _ = tx.send(DspToUi::BiasPreferencesChanged(
            state.bias.preferences.clone(),
        ));
    }
    publish(state, tx);
}

/// `taken` is the answer, or `None` if the request was for another receiver.
/// The antenna power that the switch then shows says less: it can be as
/// requested although the request failed.
fn log_answer(
    state: &DspState,
    asked: Option<std::time::Instant>,
    enabled: bool,
    taken: Option<bool>,
) {
    let idle = state.source_type == SourceType::Airspy && state.source.is_none();
    let power = antenna_power(state).filter(|_| taken.is_some());
    // With no receiver open, this is only what the next one will get.
    let in_force = power.filter(|_| !idle);
    let outcome = match taken {
        None => "receiver_changed",
        Some(true) if idle => log::STORED,
        Some(true) => log::ACCEPTED,
        Some(false) if power.is_some() => log::REFUSED,
        Some(false) => "unconfirmed",
    };
    let line = log::Setting {
        name: "bias_tee",
        requested: &enabled,
        in_force: in_force.as_ref().map(|power| power as &dyn tracing::Value),
        outcome,
        cause: None,
    };
    log::answered(state, asked, &line);
}

/// With no unique identity an idle command cannot safely recover the
/// dongle after close. Revoke live-only power while the handle is held.
pub(super) fn release_unidentified_rtl(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) {
    if state.source_type == SourceType::RtlSdr
        && state.bias.rtl_target.is_none()
        && state.bias.rtl_enabled != Some(false)
        && let Some(source) = state.source.as_mut()
    {
        match source.set_bias_tee(false) {
            Ok(()) => state.bias.rtl_enabled = Some(false),
            Err(error) => {
                state.bias.rtl_enabled = None;
                if report_if_lost(state, tx, &error) {
                    return;
                }
                state.bias.report_release_failure(
                    tx,
                    "Unidentified RTL-SDR",
                    &format!("Bias-T OFF unconfirmed. {}", reason(&error)),
                );
            }
        }
    }
}

pub(super) fn receiver_label(state: &DspState) -> String {
    if state.source_type != SourceType::Airspy {
        return format!("{:?}", state.source_type);
    }
    match state.bias.live_unit.unwrap_or(state.airspy.unit) {
        AirspyUnit::Serial(sn) => format!("Airspy {sn:016X}"),
        _ => format!(
            "Airspy (First available, session {})",
            state.bias.generation
        ),
    }
}

pub(super) fn stop(
    power: &mut Power,
    source: &mut dyn Source,
    tx: &mpsc::Sender<DspToUi>,
    receiver: &str,
    lost: Lost,
) {
    match source.stop() {
        Ok(()) => {}
        Err(SourceError::Disconnected { .. }) => power.report_lost(tx, lost),
        Err(sdr_types::SourceError::RxTerminated(reason)) => {
            let _ = tx.send(DspToUi::ReceiverFailed(reason));
        }
        Err(error) => power.report_release_failure(tx, receiver, &reason(&error)),
    }
}

/// Handle `UiToDsp::RestoreBiasPreferences`.
pub(super) fn restore_preferences(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    preferences: BiasPreferences,
) {
    if state.source.is_none() {
        state.bias.preferences = preferences;
        source_selected(state, dsp_tx);
    }
}
