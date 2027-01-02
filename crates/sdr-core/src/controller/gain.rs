//! Source-specific gain preferences. Airspy edits include the whole analog
//! profile in one write and only change software AGC after that succeeds.

use super::source::{log, refusal, send, sentence};
use super::{DspState, DspToUi, Source, SourceType, bias, mpsc};
use crate::messages::{AgcType, AirspyGain, GainEdit, GainEditId, GainOutcome};
use sdr_source_airspy::{LINEARITY_GAIN_STEPS, TENTHS_PER_LINEARITY_STEP};
use sdr_types::{GainState, SourceError};

#[derive(Default)]
pub(super) struct Preferences {
    pub airspy: AirspyGain,
    /// Latest GTK acceptance, including replies still queued at shutdown.
    pub last_accepted: Option<AirspyGain>,
    // A queued edit after a failed rollback must not replace the profile
    // we need to restore at the next successful open.
    pub reopen_required: bool,
    rtl_software: bool,
    // The two headless AGC commands allow a fourth combination the
    // three-way GTK selector cannot express.
    software_with_hardware: bool,
}

impl Preferences {
    fn airspy_software(&self) -> bool {
        self.airspy.agc == AgcType::Software || self.software_with_hardware
    }
}

/// Startup seed only. A source retained during a stop or restart still
/// owns its settings. Changing the cache alone would bypass confirmation.
pub(super) fn restore(state: &mut DspState, rtl_db: f64, rtl_agc: AgcType, airspy: AirspyGain) {
    if state.running || state.source.is_some() || state.gain.reopen_required {
        return;
    }
    if airspy.step < LINEARITY_GAIN_STEPS {
        state.gain.airspy = airspy;
        state.gain.software_with_hardware = false;
    }
    if rtl_db.is_finite() {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "RTL gain API uses whole tenths of a dB"
        )]
        let tenths = (rtl_db * 10.0).round() as i32;
        state.rtl.tuner_gain_tenths_db = tenths;
        state.rtl.tuner_gain_index = None;
    }
    state.rtl.tuner_agc_auto = rtl_agc == AgcType::Hardware;
    state.gain.rtl_software = rtl_agc == AgcType::Software;
    select_software_agc(state);
}

pub(super) fn select_software_agc(state: &mut DspState) {
    let enabled = if state.source_type == SourceType::Airspy {
        state.gain.airspy_software()
    } else {
        state.gain.rtl_software
    };
    state.radio.set_software_agc_enabled(enabled);
}

pub(super) fn apply(source: &mut dyn Source, gain: AirspyGain) -> Result<(), SourceError> {
    let tenths = i32::from(gain.step) * TENTHS_PER_LINEARITY_STEP;
    source.set_gain_profile(gain.agc != AgcType::Hardware, tenths)
}

pub(super) fn edit(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    id: Option<GainEditId>,
    change: GainEdit,
) {
    let outcome = apply_edit(state, tx, Update::Profile(change));
    if let Some(id) = id {
        if outcome == GainOutcome::Accepted {
            state.gain.last_accepted = Some(state.gain.airspy);
        }
        let _ = tx.send(DspToUi::AirspyGainResult {
            id,
            gain: state.gain.airspy,
            outcome,
        });
    }
}

#[derive(Clone, Copy)]
enum Update {
    Profile(GainEdit),
    Hardware(bool),
}

fn apply_edit(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, change: Update) -> GainOutcome {
    let asked = log::ask(state);
    if state.gain.reopen_required {
        log_edit(state, asked, change, log::REOPEN_REQUIRED);
        return GainOutcome::ReopenRequired;
    }
    let result = try_edit(state, change);
    let outcome = match &result {
        Err(_) => log::REFUSED,
        Ok(()) if state.source.is_none() => log::STORED,
        Ok(()) => log::ACCEPTED,
    };
    log_edit(state, asked, change, outcome);
    match result {
        Ok(()) => GainOutcome::Accepted,
        Err(
            error @ (SourceError::GainRestoreFailed { .. }
            | SourceError::Gain {
                state: GainState::Unknown,
                ..
            }
            | SourceError::Disconnected { .. }
            | SourceError::NotRunning),
        ) => {
            state.gain.reopen_required = true;
            if !bias::stop_after(state, tx, &error) {
                let _ = tx.send(DspToUi::Error(format!(
                    "{}. Airspy gain is unknown. Playback stopped. Press Play to restore the previous setting.",
                    sentence(&error)
                )));
            }
            GainOutcome::ReopenRequired
        }
        Err(error) => {
            let _ = tx.send(DspToUi::Error(refusal("Airspy gain change", &error)));
            GainOutcome::Rejected
        }
    }
}

/// The line of an Airspy gain edit. `in_force` is the whole profile, as an
/// edit writes it as a whole. A refused one can have left another gain on the
/// receiver, so then there is none.
fn log_edit(
    state: &DspState,
    asked: Option<std::time::Instant>,
    change: Update,
    outcome: &'static str,
) {
    if asked.is_none() {
        return;
    }
    let (setting, requested) = match change {
        Update::Profile(GainEdit::Step(step)) => ("gain_step", step.to_string()),
        Update::Profile(GainEdit::Agc(agc)) => ("agc", agc_name(agc).to_owned()),
        Update::Profile(GainEdit::Profile(profile)) => ("gain_profile", profile_text(profile)),
        Update::Hardware(enabled) => ("tuner_agc", enabled.to_string()),
    };
    let known = [log::ACCEPTED, log::STORED].contains(&outcome);
    let in_force = known.then(|| profile_text(state.gain.airspy));
    let line = log::Setting {
        name: setting,
        requested: &requested,
        in_force: in_force.as_ref().map(|text| text as &dyn tracing::Value),
        outcome,
        cause: None,
    };
    log::answered(state, asked, &line);
}

fn profile_text(gain: AirspyGain) -> String {
    format!("step {}, agc {}", gain.step, agc_name(gain.agc))
}

fn agc_name(agc: AgcType) -> &'static str {
    match agc {
        AgcType::Off => "off",
        AgcType::Hardware => "hardware",
        AgcType::Software => "software",
    }
}

fn try_edit(state: &mut DspState, change: Update) -> Result<(), SourceError> {
    if state.source_type != SourceType::Airspy {
        return Err(SourceError::InvalidParameter(
            "Airspy is not selected".into(),
        ));
    }
    // Idle edits with no source set the preference for Play. Never
    // treat a retained, stopped handle as confirmation of a live write.
    if state.running != state.source.is_some() {
        return Err(SourceError::InvalidParameter(
            "Airspy is changing state".into(),
        ));
    }
    let mut request = state.gain.airspy;
    let mut dual = state.gain.software_with_hardware;
    match change {
        Update::Profile(GainEdit::Step(step)) => request.step = step,
        Update::Profile(GainEdit::Profile(profile)) => {
            request = profile;
            dual = false;
        }
        Update::Profile(GainEdit::Agc(mode)) => {
            request.agc = mode;
            dual = false;
        }
        Update::Hardware(enabled) => {
            let software = state.gain.airspy_software();
            dual = enabled && software;
            request.agc = if enabled {
                AgcType::Hardware
            } else {
                manual_mode(software)
            };
        }
    }
    if request.step >= LINEARITY_GAIN_STEPS {
        return Err(SourceError::InvalidParameter(format!(
            "invalid linearity step {}",
            request.step
        )));
    }
    if let Some(source) = &mut state.source {
        apply(source.as_mut(), request)?;
    }
    state.gain.airspy = request;
    state.gain.software_with_hardware = dual;
    select_software_agc(state);
    Ok(())
}

/// Non-GTK callers can still use the numeric and indexed gain commands.
pub(super) fn set_legacy_step(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, value: f64) {
    let Some(step) =
        (0..LINEARITY_GAIN_STEPS).find(|&s| (f64::from(s) - value).abs() < f64::EPSILON)
    else {
        let _ = tx.send(DspToUi::Error(format!(
            "Invalid Airspy linearity step {value}"
        )));
        return;
    };
    edit(state, tx, None, GainEdit::Step(step));
}

pub(super) fn set_hardware_agc(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, enabled: bool) {
    if state.source_type == SourceType::Airspy {
        apply_edit(state, tx, Update::Hardware(enabled));
        return;
    }
    state.rtl.tuner_agc_auto = enabled;
    if let Err(error) = send(state, "tuner_agc", &enabled, |source| {
        source.set_gain_mode(!enabled)
    }) {
        super::source::change_failed(state, tx, "AGC", &error);
    }
}

/// Headless software-only commands never reprogram the tuner.
pub(super) fn set_software_agc(state: &mut DspState, enabled: bool) {
    if state.source_type != SourceType::Airspy {
        state.gain.rtl_software = enabled;
    } else if !state.gain.reopen_required {
        if state.gain.airspy.agc == AgcType::Hardware {
            state.gain.software_with_hardware = enabled;
        } else {
            state.gain.airspy.agc = manual_mode(enabled);
        }
    }
    select_software_agc(state);
}

fn manual_mode(software: bool) -> AgcType {
    if software {
        AgcType::Software
    } else {
        AgcType::Off
    }
}
