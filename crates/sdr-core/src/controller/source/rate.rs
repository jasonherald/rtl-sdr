//! Sample rate and decimation.

use super::{
    DspState, DspToUi, SourceType, acars_lock_rejects_geometry_change, auto_decimation_ratio,
    change_failed, iq_recording_rejects_rate_change, log, mpsc,
    orbcomm_lock_rejects_geometry_change, rebuild_frontend, rebuild_vfo_echoing,
    report_rate_and_span,
};
use crate::controller::refused;
use sdr_types::SourceError;

/// The setting's name in the log.
const SAMPLE_RATE: &str = "sample_rate_hz";

/// Answer every Airspy edit, even when a recording or geometry lock
/// refuses it before the source is touched.
pub(in crate::controller) fn handle_set_sample_rate(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    id: crate::messages::RateEditId,
    rate: f64,
) {
    // RTL and network rows save the requested index immediately. Keep
    // that preference for the next source switch even when a recording
    // blocks the live change. The current stream keeps its accepted rate.
    if state.source_type != SourceType::Airspy && rate.is_finite() && rate > 0.0 {
        state.rates.rtl_hz = rate;
    }
    let accepted = try_set_sample_rate(state, dsp_tx, rate);
    if state.source_type == SourceType::Airspy {
        let _ = dsp_tx.send(DspToUi::AirspyRateResult {
            source_id: state.source_id,
            id,
            current_hz: state.sample_rate,
            accepted,
        });
    }
}

fn try_set_sample_rate(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, rate: f64) -> bool {
    if acars_lock_rejects_geometry_change(state, dsp_tx, "SetSampleRate")
        || orbcomm_lock_rejects_geometry_change(state, dsp_tx, "SetSampleRate")
        || iq_recording_rejects_rate_change(state, dsp_tx, "SetSampleRate")
    {
        return false;
    }
    let airspy = state.source_type == SourceType::Airspy;
    if !rate.is_finite() || rate <= 0.0 {
        log::impossible(state, SAMPLE_RATE, &rate, &"not a sample rate");
        let _ = dsp_tx.send(DspToUi::Error("Invalid sample rate".into()));
        return false;
    }
    // Preserve the existing RTL retry on Stop/Play after a driver failure.
    // A recording or geometry refusal above must leave this value alone.
    if !airspy {
        state.rates.configured = rate;
    }
    let applied = match send_rate(state, rate) {
        Ok(applied) => applied,
        Err(e) => {
            change_failed(state, dsp_tx, "Sample rate", &e);
            return false;
        }
    };
    if airspy {
        state.rates.airspy_hz = Some(applied);
        state.rates.configured = applied;
        // Rounding to the active firmware entry leaves RX intact.
        if state.source.is_some() && applied.to_bits() == state.sample_rate.to_bits() {
            return true;
        }
    }
    state.sample_rate = applied;
    apply_rate_to_frontend(state, dsp_tx);
    true
}

/// Ask the open source for a rate, and log its answer. Returns the rate that
/// is then in force. While stopped the choice is a request for the next open.
fn send_rate(state: &mut DspState, rate: f64) -> Result<f64, SourceError> {
    let asked = log::ask(state);
    let answer = state.source.as_mut().map(|source| {
        let result = source.set_sample_rate(rate);
        (result, source.sample_rate())
    });
    let in_force = answer
        .as_ref()
        .filter(|(result, _)| is_proven(state.source_type, result))
        .map(|(_, in_force)| *in_force);
    let result = answer.as_ref().map(|(result, _)| result);
    let line = log::Setting {
        name: SAMPLE_RATE,
        requested: &rate,
        in_force: in_force.as_ref().map(|hz| hz as &dyn tracing::Value),
        outcome: log::tuner_outcome(state.source_type, result),
        cause: None,
    };
    log::answered(state, asked, &line);
    match answer {
        None => Ok(rate),
        Some((result, in_force)) => result.map(|()| in_force),
    }
}

/// Whether the rate that the source reports after this answer is in force. A
/// source reports the old one after any error, also if only half of the
/// change was written.
fn is_proven(source_type: SourceType, answer: &Result<(), SourceError>) -> bool {
    match answer {
        // The server does not say what it made of it.
        Ok(()) => source_type != SourceType::RtlTcp,
        // Nothing was sent.
        Err(SourceError::InvalidParameter(_)) => true,
        // An Airspy has put the old rate back. An RTL-SDR undoes nothing.
        Err(SourceError::SampleRate { .. }) => source_type == SourceType::Airspy,
        Err(_) => false,
    }
}

/// Frontend follow-through for [`handle_set_sample_rate`]: auto-pick
/// the decimation ratio for the new rate, rebuild the frontend and
/// VFO, and echo the applied rates. Split out per the 50-NLOC gate
/// (#816 PR B).
pub(super) fn apply_rate_to_frontend(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    // Match open_source. A device can clamp the request to a lower
    // firmware rate, changing the largest usable decimation ratio.
    let rate = state.sample_rate;
    let if_rate = state.radio.demod_config().if_sample_rate;
    let auto_decim = auto_decimation_ratio(rate, if_rate);
    if auto_decim != state.frontend.decim_ratio() {
        tracing::info!(
            sample_rate = rate,
            auto_decim,
            effective = rate / f64::from(auto_decim),
            "auto-adjusting decimation for sample rate"
        );
        if let Err(e) = state.frontend.set_decimation(auto_decim) {
            tracing::warn!("auto-decimation failed: {e}");
        }
    }

    match rebuild_frontend(state) {
        Ok(()) => {
            if let Err(e) = rebuild_vfo_echoing(state, dsp_tx) {
                tracing::warn!("VFO rebuild on sample rate change failed: {e}");
                let _ = dsp_tx.send(DspToUi::Error(format!("VFO rebuild failed: {e}")));
            }
            report_rate_and_span(state, dsp_tx);
        }
        Err(e) => {
            tracing::warn!("frontend rebuild failed: {e}");
            let _ = dsp_tx.send(DspToUi::Error(format!("Frontend rebuild: {e}")));
        }
    }
}

/// Handler for `UiToDsp::SetDecimation`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_set_decimation(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    ratio: u32,
) {
    if acars_lock_rejects_geometry_change(state, dsp_tx, "SetDecimation") {
        return;
    }
    // Issue #865, CR round 4 — this command sets decimation directly,
    // which is exactly what Orbcomm's engage forces to 1; reject it
    // outright while engaged rather than let it silently walk away.
    if orbcomm_lock_rejects_geometry_change(state, dsp_tx, "SetDecimation") {
        return;
    }
    let asked = log::ask(state);
    let is_new = ratio != state.frontend.decim_ratio();
    let result = state.frontend.set_decimation(ratio);
    let line = log::Setting {
        name: "decimation",
        requested: &ratio,
        in_force: Some(&state.frontend.decim_ratio()),
        outcome: if result.is_ok() {
            log::ACCEPTED
        } else {
            log::REFUSED
        },
        cause: None,
    };
    log::answered(state, asked, &line);
    if let Err(e) = result {
        tracing::warn!("set decimation failed: {e}");
        let _ = dsp_tx.send(DspToUi::Error(format!("Decimation failed: {e}")));
    } else {
        // A hop to another mode chooses a ratio too, but it is the same one on
        // every visit to its channel.
        if is_new {
            super::scanner::quiet_levels::clear(state, || {
                super::scanner::log::Emptied::Setting(Some("decimation"))
            });
        }
        // Rebuild VFO for the new effective sample rate.
        if let Err(e) = rebuild_vfo_echoing(state, dsp_tx) {
            tracing::warn!("VFO rebuild on decimation change failed: {e}");
            let _ = dsp_tx.send(DspToUi::Error(format!("VFO rebuild failed: {e}")));
        }
        report_rate_and_span(state, dsp_tx);
    }
}

/// Handle `UiToDsp::RestoreSampleRates`.
pub(in crate::controller) fn handle_restore_sample_rates(
    state: &mut DspState,
    rtl_hz: f64,
    airspy_hz: u32,
) {
    const COMMAND: &str = "RestoreSampleRates";
    if state.running {
        refused::debug(COMMAND, refused::ALREADY_RUNNING);
    } else if rtl_hz.is_finite() && rtl_hz > 0.0 && airspy_hz > 0 {
        state.rates.rtl_hz = rtl_hz;
        state.rates.airspy_hz = Some(f64::from(airspy_hz));
    } else {
        refused::debug(COMMAND, refused::VALUE_INVALID);
    }
}
