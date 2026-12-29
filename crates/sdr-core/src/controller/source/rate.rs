//! Sample rate and decimation.

use super::{
    DspState, DspToUi, SourceType, acars_lock_rejects_geometry_change, auto_decimation_ratio,
    iq_recording_rejects_rate_change, mpsc, orbcomm_lock_rejects_geometry_change, rebuild_frontend,
    rebuild_vfo_echoing, stop_if_airspy_lost,
};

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
        state.rtl_rate_hz = rate;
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
    tracing::debug!(sample_rate = rate, "set sample rate");
    let airspy = state.source_type == SourceType::Airspy;
    if !rate.is_finite() || rate <= 0.0 {
        let _ = dsp_tx.send(DspToUi::Error("Invalid sample rate".into()));
        return false;
    }
    // Preserve the existing RTL retry on Stop/Play after a driver failure.
    // A recording or geometry refusal above must leave this value alone.
    if !airspy {
        state.configured_sample_rate = rate;
    }
    let applied = if let Some(source) = &mut state.source {
        if let Err(e) = source.set_sample_rate(rate) {
            stop_if_airspy_lost(state, dsp_tx, &e);
            tracing::warn!("set sample rate failed: {e}");
            let _ = dsp_tx.send(DspToUi::Error(format!("Sample rate failed: {e}")));
            return false;
        }
        source.sample_rate()
    } else {
        // While stopped the choice is a request for the next open.
        rate
    };
    if airspy {
        state.airspy_rate_hz = Some(applied);
        state.configured_sample_rate = applied;
        // Rounding to the active firmware entry leaves RX intact.
        if state.source.is_some() && applied.to_bits() == state.sample_rate.to_bits() {
            return true;
        }
    }
    state.sample_rate = applied;
    apply_rate_to_frontend(state, dsp_tx);
    true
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
            let _ = dsp_tx.send(DspToUi::SampleRateChanged(
                state.frontend.effective_sample_rate(),
            ));
            let _ = dsp_tx.send(DspToUi::DisplayBandwidth(state.frontend.sample_rate()));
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
    tracing::debug!(ratio, "set decimation");
    if let Err(e) = state.frontend.set_decimation(ratio) {
        tracing::warn!("set decimation failed: {e}");
        let _ = dsp_tx.send(DspToUi::Error(format!("Decimation failed: {e}")));
    } else {
        // Rebuild VFO for the new effective sample rate.
        if let Err(e) = rebuild_vfo_echoing(state, dsp_tx) {
            tracing::warn!("VFO rebuild on decimation change failed: {e}");
            let _ = dsp_tx.send(DspToUi::Error(format!("VFO rebuild failed: {e}")));
        }
        let _ = dsp_tx.send(DspToUi::SampleRateChanged(
            state.frontend.effective_sample_rate(),
        ));
        let _ = dsp_tx.send(DspToUi::DisplayBandwidth(state.frontend.sample_rate()));
    }
}

/// Handle `UiToDsp::RestoreSampleRates`.
pub(in crate::controller) fn handle_restore_sample_rates(
    state: &mut DspState,
    rtl_hz: f64,
    airspy_hz: u32,
) {
    if !state.running && rtl_hz.is_finite() && rtl_hz > 0.0 && airspy_hz > 0 {
        state.rtl_rate_hz = rtl_hz;
        state.airspy_rate_hz = Some(f64::from(airspy_hz));
    }
}
