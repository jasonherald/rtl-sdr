//! Front end and VFO: rebuild after a rate or mode change, decimation choice,
//! FFT size and window.

use super::{DspState, DspToUi, IqFrontend, RxVfo, mpsc, reset_if_retuned};

/// Reset the per-tune engine state that MUST NOT carry over a
/// frequency / demod / bandwidth change:
///
/// 1. The controller-side squelch-edge trackers
///    (`state.scan.squelch` for the scanner +
///    `state.transcription.squelch_was_open` for the offline
///    transcription tap) — so a fresh `SquelchEdge::Open` at
///    the new channel isn't suppressed by the previous
///    channel's trailing open state. Originally added for the
///    scanner retune path (PR #372 round 3); the same risk
///    applies to every manual tune / mode / bandwidth change.
///
/// 2. The quiet level that auto-squelch learned
///    (`state.radio.rearm_auto_squelch`) — it rises only after
///    a minute with the gate closed; carrying it from one band
///    to another leaves the threshold at the wrong value, so
///    the new channel opens on noise (old band was quieter) or
///    stays closed on a signal (old band was louder). No-op
///    when auto-squelch is disabled. Per issue #374. The
///    sequential scanner then gives the gate what it
///    remembers of the channel (`scanner::quiet_levels`).
///
/// Call from every retune of the center frequency
/// (`UiToDsp::Tune`, the scanner, a scheduled pass, the ACARS
/// lock, a cluster), from `SetDemodMode` and `SetBandwidth`,
/// and when a cluster resets the manual path. Cheap — three
/// field writes plus an `if`-guarded reset.
pub(in crate::controller) fn on_tune_change(state: &mut DspState) {
    state.scan.squelch = sdr_scanner::SquelchState::Closed;
    state.transcription.squelch_was_open = false;
    state.radio.rearm_auto_squelch();
}

/// Rebuild the IQ frontend with the current sample rate, preserving user settings.
pub(in crate::controller) fn rebuild_frontend(state: &mut DspState) -> Result<(), String> {
    let mut new_frontend = IqFrontend::new(
        state.sample_rate,
        state.frontend.decim_ratio(),
        state.frontend.fft_size(),
        state.fft.window_fn,
        state.conditioning.dc_blocking,
    )
    .map_err(|e| format!("frontend rebuild: {e}"))?;

    apply_persisted_frontend_settings(state, &mut new_frontend);
    state.frontend = new_frontend;
    Ok(())
}

/// Restore user settings after rebuilding the receive path. Display-only
/// changes update the FFT in place and leave the signal path untouched.
fn apply_persisted_frontend_settings(state: &DspState, frontend: &mut IqFrontend) {
    frontend.set_invert_iq(state.conditioning.invert_iq);
    frontend.set_iq_correction(state.conditioning.iq_correction);
    frontend.set_fft_rate(state.fft.rate);
    frontend.set_fft_enabled(state.fft.enabled);
}

/// Build or rebuild the `RxVfo` from the current frontend and demod configuration.
///
/// Also tells `RadioModule` that its input is now at the demod IF rate (since the
/// VFO handles resampling from the frontend effective rate to the IF rate).
/// Rebuild the VFO for the current frontend rate, demod IF rate,
/// bandwidth and offset. Transactional: the new VFO is built and the
/// radio input rate applied before `state.channel.vfo_offset` / `state.channel.vfo`
/// are committed, so a failure leaves the previous VFO and offset in
/// place. Returns `Ok(true)` when the retained offset had to be clamped
/// to the new reachable span (#699) — callers with a UI channel should
/// echo `VfoOffsetChanged` in that case; see [`rebuild_vfo_echoing`].
pub(in crate::controller) fn rebuild_vfo(state: &mut DspState) -> Result<bool, String> {
    let effective_rate = state.frontend.effective_sample_rate();
    let reachable = vfo_reachable_offset_hz(effective_rate);
    let applied_offset = state.channel.vfo_offset.clamp(-reachable, reachable);
    let offset_clamped = (applied_offset - state.channel.vfo_offset).abs() > f64::EPSILON;
    let demod_cfg = state.radio.demod_config();
    let if_rate = demod_cfg.if_sample_rate;

    let vfo = RxVfo::new(
        effective_rate,
        if_rate,
        state.channel.bandwidth,
        applied_offset,
    )
    .map_err(|e| format!("RxVfo build: {e}"))?;

    // Tell RadioModule it receives samples at the demod IF rate — no internal
    // resampling needed since the VFO already handled it.
    state
        .radio
        .set_input_sample_rate(if_rate)
        .map_err(|e| format!("radio input rate: {e}"))?;

    // Both succeeded — commit.
    if offset_clamped {
        tracing::warn!(
            previous_hz = state.channel.vfo_offset,
            clamped_hz = applied_offset,
            reachable_hz = reachable,
            "VFO offset outside the new ±effective/2 span; clamped"
        );
        reset_if_retuned(state, state.channel.vfo_offset, applied_offset);
    }
    state.channel.vfo_offset = applied_offset;
    state.channel.vfo = Some(vfo);

    tracing::debug!(
        frontend_rate = effective_rate,
        if_rate,
        bandwidth = state.channel.bandwidth,
        offset = state.channel.vfo_offset,
        "RxVfo rebuilt"
    );
    Ok(offset_clamped)
}

/// [`rebuild_vfo`] plus the `VfoOffsetAdjusted` echo when the retained
/// offset was clamped, so the UI overlay / frequency readout follow the
/// engine after a decimation, sample-rate or demod-mode transition.
pub(in crate::controller) fn rebuild_vfo_echoing(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
) -> Result<(), String> {
    if rebuild_vfo(state)? {
        super::radio::publish_squelch_status(state, dsp_tx);
        let _ = dsp_tx.send(DspToUi::VfoOffsetAdjusted(state.channel.vfo_offset));
    }
    Ok(())
}

/// Tell the UI the effective rate (the source rate after the frontend's
/// decimation) and the span the spectrum now covers. Call it after every
/// change to the source rate or the frontend decimation, once the frontend
/// is rebuilt, and after every start. A scanner hop to another mode is an
/// exception, and so are the start and the end of a cluster scan: they
/// change only the decimation, and report only the rate.
///
/// The FFT covers the raw source rate, and each frame is stamped with it.
/// The UI drops every frame whose span differs from the last
/// `DisplayBandwidth` it was sent (#1164), so a rate change that is not
/// reported stops the spectrum and waterfall until the next one that is
/// (#1060).
pub(in crate::controller) fn report_rate_and_span(
    state: &DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
) {
    let _ = dsp_tx.send(DspToUi::SampleRateChanged(
        state.frontend.effective_sample_rate(),
    ));
    let _ = dsp_tx.send(DspToUi::DisplayBandwidth(state.frontend.sample_rate()));
}

/// Compute the optimal power-of-2 decimation ratio to bring the sample rate
/// close to the demod IF rate. The effective rate will be >= `if_rate` (never
/// below, since undersampling causes aliasing).
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(in crate::controller) fn auto_decimation_ratio(sample_rate: f64, if_rate: f64) -> u32 {
    if sample_rate <= if_rate {
        return 1;
    }
    // Largest power-of-2 that keeps effective rate >= if_rate
    let ratio = (sample_rate / if_rate).floor() as u32;
    if ratio < 2 {
        return 1;
    }
    // Round down to nearest power of 2
    let pow2 = 1_u32 << ratio.ilog2();
    pow2.clamp(1, sdr_dsp::decim_taps::MAX_RATIO)
}

/// A frontend decimation with the source rate it divided.
///
/// A ratio is a choice for one rate. At another rate it gives another
/// effective rate, which can lie below the one the demodulator needs. So
/// a decoder lock or a cluster scan that puts back the ratio it saved does
/// so only at the rate the ratio was chosen for (#1075).
#[derive(Clone, Copy, Debug)]
pub(in crate::controller) struct PriorDecimation {
    pub(in crate::controller) ratio: u32,
    pub(in crate::controller) of_rate_hz: f64,
}

impl PriorDecimation {
    /// The ratio for a receiver that runs at `rate_hz` and feeds a
    /// demodulator that needs `if_rate_hz`: this one at the rate it was
    /// chosen for, which keeps a manual choice, and the automatic one at
    /// any other rate.
    pub(in crate::controller) fn restored_at(self, rate_hz: f64, if_rate_hz: f64) -> u32 {
        if rate_hz.to_bits() == self.of_rate_hz.to_bits() {
            self.ratio
        } else {
            auto_decimation_ratio(rate_hz, if_rate_hz)
        }
    }
}

/// The frontend decimation of a decoder lock's geometry change.
#[derive(Clone, Copy, Debug)]
pub(in crate::controller) enum LockDecimation {
    /// The lock's own ratio, at whatever rate the receiver gives.
    Forced(u32),
    /// The ratio that the lock saved, for the way back.
    Restored(PriorDecimation),
}

impl LockDecimation {
    /// The ratio to apply once the receiver runs at `rate_hz`.
    pub(in crate::controller) fn ratio_at(self, rate_hz: f64, if_rate_hz: f64) -> u32 {
        match self {
            Self::Forced(ratio) => ratio,
            Self::Restored(prior) => prior.restored_at(rate_hz, if_rate_hz),
        }
    }
}

/// Largest VFO offset the post-decimation chain can reach without
/// aliasing: half the effective sample rate (#699).
pub(in crate::controller) fn vfo_reachable_offset_hz(effective_sample_rate_hz: f64) -> f64 {
    effective_sample_rate_hz / 2.0
}

/// Handler for `UiToDsp::SetFftSize`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_set_fft_size(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    size: usize,
) {
    tracing::debug!(fft_size = size, "set FFT size");
    match state.frontend.set_display_fft(size, state.fft.window_fn) {
        Ok(()) => state.bufs.fft.resize(size, 0.0),
        Err(e) => {
            tracing::warn!("set FFT size failed: {e}");
            let _ = dsp_tx.send(DspToUi::Error(format!("FFT size failed: {e}")));
        }
    }
}

/// Handler for `UiToDsp::SetWindowFunction`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_set_window_function(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    window: sdr_pipeline::iq_frontend::FftWindow,
) {
    tracing::debug!(?window, "set window function");
    match state
        .frontend
        .set_display_fft(state.frontend.fft_size(), window)
    {
        Ok(()) => state.fft.window_fn = window,
        Err(e) => {
            tracing::warn!("set window function failed: {e}");
            let _ = dsp_tx.send(DspToUi::Error(format!("Window function failed: {e}")));
        }
    }
}

/// Handle `UiToDsp::SetDcBlocking`.
pub(in crate::controller) fn handle_set_dc_blocking(state: &mut DspState, enabled: bool) {
    tracing::debug!(enabled, "set DC blocking");
    state.conditioning.dc_blocking = enabled;
    if let Err(e) = state.frontend.set_dc_blocking(enabled) {
        tracing::warn!("set DC blocking failed: {e}");
    }
}

/// Handle `UiToDsp::SetIqInversion`.
pub(in crate::controller) fn handle_set_iq_inversion(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    enabled: bool,
) {
    tracing::debug!(enabled, "set IQ inversion");
    state.conditioning.invert_iq = enabled;
    state.frontend.set_invert_iq(enabled);
    let _ = dsp_tx.send(DspToUi::IqInversionApplied(enabled));
}

/// Handle `UiToDsp::SetIqCorrection`.
pub(in crate::controller) fn handle_set_iq_correction(state: &mut DspState, enabled: bool) {
    // Adaptive I/Q-imbalance (image) correction — its own
    // pipeline stage, NOT the DC blocker. The two used to share
    // `state.conditioning.dc_blocking`, so the startup replay of this switch
    // (default off) silently disabled DC blocking (default on)
    // on every launch. Per #692.
    tracing::debug!(enabled, "set IQ correction");
    state.conditioning.iq_correction = enabled;
    state.frontend.set_iq_correction(enabled);
}

/// Handle `UiToDsp::SetFftRate`.
pub(in crate::controller) fn handle_set_fft_rate(state: &mut DspState, fps: f64) {
    tracing::debug!(fps, "set FFT rate");
    state.fft.rate = fps;
    state.frontend.set_fft_rate(fps);
}

/// Handle `UiToDsp::SetFftEnabled`.
pub(in crate::controller) fn handle_set_fft_enabled(state: &mut DspState, enabled: bool) {
    tracing::debug!(enabled, "set FFT enabled");
    state.fft.enabled = enabled;
    state.frontend.set_fft_enabled(enabled);
}
