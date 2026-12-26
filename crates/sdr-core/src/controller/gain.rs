//! Source-specific gain preferences. Airspy edits include the whole analog
//! profile in one write and only change software AGC after that succeeds.

use super::{DspState, DspToUi, Source, SourceType, mpsc, stop_source};
use crate::messages::{AgcType, AirspyGain, GainEdit, GainEditId, GainOutcome};
use sdr_source_airspy::LINEARITY_GAIN_STEPS;
use sdr_types::SourceError;

#[derive(Default)]
pub(super) struct Preferences {
    pub airspy: AirspyGain,
    pub edited: bool,
    // A queued edit after a failed rollback must not replace the profile
    // we need to restore at the next successful open.
    pub reopen_required: bool,
    rtl_software: bool,
}

pub(super) fn restore(state: &mut DspState, rtl_db: f64, rtl_agc: AgcType, airspy: AirspyGain) {
    if state.running || state.source.is_some() {
        return;
    }
    if airspy.step < LINEARITY_GAIN_STEPS {
        state.gain.airspy = airspy;
    }
    if rtl_db.is_finite() {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "RTL gain API uses whole tenths of a dB"
        )]
        let tenths = (rtl_db * 10.0).round() as i32;
        state.tuner_gain_tenths_db = tenths;
        state.tuner_gain_index = None;
    }
    state.tuner_agc_auto = rtl_agc == AgcType::Hardware;
    state.gain.rtl_software = rtl_agc == AgcType::Software;
    select_software_agc(state);
}

pub(super) fn select_software_agc(state: &mut DspState) {
    let enabled = if state.source_type == SourceType::Airspy {
        state.gain.airspy.agc == AgcType::Software
    } else {
        state.gain.rtl_software
    };
    state.radio.set_software_agc_enabled(enabled);
}

pub(super) fn apply(source: &mut dyn Source, gain: AirspyGain) -> Result<(), SourceError> {
    source.set_gain_profile(gain.agc != AgcType::Hardware, i32::from(gain.step) * 10)
}

pub(super) fn edit(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    id: Option<GainEditId>,
    change: GainEdit,
) {
    let outcome = if state.gain.reopen_required {
        GainOutcome::ReopenRequired
    } else {
        apply_edit(state, tx, change)
    };
    if let Some(id) = id {
        let _ = tx.send(DspToUi::AirspyGainResult {
            id,
            gain: state.gain.airspy,
            outcome,
        });
    }
}

fn apply_edit(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, change: GainEdit) -> GainOutcome {
    match try_edit(state, change) {
        Ok(()) => GainOutcome::Accepted,
        Err(error @ (SourceError::GainRestoreFailed { .. } | SourceError::NotRunning)) => {
            state.gain.reopen_required = true;
            stop_source(state, tx);
            let _ = tx.send(DspToUi::Error(format!(
                "{error}. Airspy gain is unknown. Playback stopped. Press Play to restore the previous setting."
            )));
            GainOutcome::ReopenRequired
        }
        Err(error) => {
            let _ = tx.send(DspToUi::Error(format!(
                "Airspy gain change failed: {error}"
            )));
            GainOutcome::Rejected
        }
    }
}

fn try_edit(state: &mut DspState, change: GainEdit) -> Result<(), SourceError> {
    if state.source_type != SourceType::Airspy {
        return Err(SourceError::InvalidParameter(
            "Airspy is not selected".into(),
        ));
    }
    let mut request = state.gain.airspy;
    match change {
        GainEdit::Step(step) if step < LINEARITY_GAIN_STEPS => request.step = step,
        GainEdit::Step(step) => {
            return Err(SourceError::InvalidParameter(format!(
                "invalid linearity step {step}"
            )));
        }
        GainEdit::Agc(mode) => request.agc = mode,
    }
    if let Some(source) = &mut state.source {
        apply(source.as_mut(), request)?;
    }
    state.gain.airspy = request;
    state.gain.edited = true;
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
        set_agc_flag(state, tx, enabled, AgcType::Hardware);
        return;
    }
    state.tuner_agc_auto = enabled;
    if let Some(source) = &mut state.source
        && let Err(error) = source.set_gain_mode(!enabled)
    {
        let _ = tx.send(DspToUi::Error(format!("AGC failed: {error}")));
    }
}

pub(super) fn set_software_agc(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, enabled: bool) {
    if state.source_type == SourceType::Airspy {
        set_agc_flag(state, tx, enabled, AgcType::Software);
        return;
    }
    state.gain.rtl_software = enabled;
    select_software_agc(state);
}

fn set_agc_flag(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, enabled: bool, mode: AgcType) {
    if enabled || state.gain.airspy.agc == mode {
        edit(
            state,
            tx,
            None,
            GainEdit::Agc(if enabled { mode } else { AgcType::Off }),
        );
    }
}
