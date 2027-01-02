//! Demodulator-facing command handlers (mode, bandwidth).

use super::{
    DspState, DspToUi, acars_lock_rejects_geometry_change, auto_decimation_ratio, mpsc,
    on_tune_change, orbcomm_lock_rejects_geometry_change, rebuild_vfo_echoing,
    report_rate_and_span,
};
use super::{activity_log, transcription};
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::af_chain::CtcssMode;
use sdr_types::DemodMode;
use sdr_types::diag::{self, GateLine, GateLog, hundredths};

/// The last state of the CTCSS and voice-squelch gates that the UI was told.
pub(super) struct Gates {
    /// Last observed CTCSS sustained-gate state, used to emit
    /// `DspToUi::CtcssSustainedChanged` only on edges so the UI
    /// status indicator can subscribe without the channel being
    /// flooded at detector-window rate. Initialized to `false` to
    /// match the detector's initial closed state.
    pub(super) ctcss_was_sustained: bool,
    /// Last observed voice-squelch open state. Mirrors the CTCSS
    /// tracker pattern — we only emit edge events, and the UI
    /// status indicator subscribes to those. The initial value
    /// intentionally starts as `true` to match the `Off` default
    /// (gate permanently open); the first real edge fires when
    /// the user picks Syllabic or Snr and the fresh detector
    /// reports closed.
    pub(super) voice_squelch_was_open: bool,
    tone_log: GateLog,
    voice_log: GateLog,
}

impl Gates {
    /// The state of a new engine.
    pub(super) fn new() -> Self {
        Self {
            ctcss_was_sustained: false,
            voice_squelch_was_open: true,
            tone_log: GateLog::not_gating(),
            voice_log: GateLog::not_gating(),
        }
    }
}

/// Log what the tone and voice gates decided, and why, if it has changed.
fn log_gates(state: &mut DspState) {
    let clock = state.clock;
    let now = || tracing::enabled!(target: diag::GATE, tracing::Level::DEBUG).then(clock);
    let gating = state.radio.ctcss_mode() != CtcssMode::Off;
    let open = state.radio.ctcss_sustained();
    for line in state
        .gates
        .tone_log
        .observe(gating, open, now)
        .into_iter()
        .flatten()
    {
        log_tone_gate(state, line);
    }
    let gating = state.radio.af_chain().voice_squelch_mode().is_active();
    let open = state.radio.voice_squelch_open();
    for line in state
        .gates
        .voice_log
        .observe(gating, open, now)
        .into_iter()
        .flatten()
    {
        log_voice_gate(state, line);
    }
}

fn log_tone_gate(state: &DspState, (transition, suppressed): GateLine) {
    let (mode, tone_hz) = match state.radio.ctcss_mode() {
        CtcssMode::Off => ("off", None),
        CtcssMode::Tone(hz) => ("tone", Some(hundredths(hz))),
    };
    tracing::debug!(
        target: diag::GATE,
        gate = "tone",
        transition,
        mode,
        tone_hz,
        threshold_ratio = hundredths(state.radio.ctcss_threshold()),
        suppressed,
        "gate transition"
    );
}

fn log_voice_gate(state: &DspState, (transition, suppressed): GateLine) {
    // The mode in force: outside NFM it is off, whatever is chosen.
    let (mode, threshold_ratio, threshold_db) = match state.radio.af_chain().voice_squelch_mode() {
        VoiceSquelchMode::Off => ("off", None, None),
        VoiceSquelchMode::Syllabic { threshold } => ("syllabic", Some(threshold), None),
        VoiceSquelchMode::Snr { threshold_db } => ("snr", None, Some(threshold_db)),
    };
    tracing::debug!(
        target: diag::GATE,
        gate = "voice",
        transition,
        mode,
        threshold_ratio = threshold_ratio.map(hundredths),
        threshold_db = threshold_db.map(hundredths),
        suppressed,
        "gate transition"
    );
}

/// Publish detector edges after processing audio or changing station.
/// A retune can close a gate before the next IQ block arrives.
pub(super) fn publish_squelch_status(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    log_gates(state);
    let tone = state.radio.ctcss_sustained();
    if tone != state.gates.ctcss_was_sustained {
        let _ = dsp_tx.send(DspToUi::CtcssSustainedChanged(tone));
        state.gates.ctcss_was_sustained = tone;
    }
    let voice = state.radio.voice_squelch_open();
    if voice != state.gates.voice_squelch_was_open {
        let _ = dsp_tx.send(DspToUi::VoiceSquelchOpenChanged(voice));
        state.gates.voice_squelch_was_open = voice;
    }
}

/// Say the voice gate's state again, moved or not. The UI redraws the voice
/// squelch when a scan ends and shows its gate as closed; a gate that stayed
/// open through the end sends no edge to put that right.
pub(super) fn republish_voice_gate(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    let voice = state.radio.voice_squelch_open();
    let _ = dsp_tx.send(DspToUi::VoiceSquelchOpenChanged(voice));
    state.gates.voice_squelch_was_open = voice;
}

/// Handler for `UiToDsp::SetDemodMode`, extracted from `handle_command`
/// (#816 PR B).
pub(super) fn handle_set_demod_mode(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    mode: DemodMode,
) {
    if acars_lock_rejects_geometry_change(state, dsp_tx, "SetDemodMode") {
        return;
    }
    // Mode switches auto-adjust frontend decimation for the new IF
    // rate below — that would silently walk it away from Orbcomm's
    // forced 1 while engaged. Issue #865, CR round 4.
    if orbcomm_lock_rejects_geometry_change(state, dsp_tx, "SetDemodMode") {
        return;
    }
    // INFO-level so silent-fail demod regressions can be diagnosed
    // by grepping the log alone. Pairs with `tune_to_target`'s
    // TUNE_REQUEST line on the UI side.
    tracing::info!(target: "set_demod_mode", ?mode, "DSP_APPLY_REQUEST");
    on_tune_change(state);
    let old_mode = state.radio.current_mode();
    if let Err(e) = state.radio.set_mode(mode) {
        tracing::warn!("set demod mode failed: {e}");
        let _ = dsp_tx.send(DspToUi::Error(format!("Mode switch failed: {e}")));
    } else {
        // Reset bandwidth to the new mode's default.
        state.channel.bandwidth = state.radio.demod_config().default_bandwidth;

        // Auto-adjust decimation for the new demod's IF rate.
        let if_rate = state.radio.demod_config().if_sample_rate;
        let auto_decim = auto_decimation_ratio(state.sample_rate, if_rate);
        if auto_decim != state.frontend.decim_ratio() {
            tracing::info!(auto_decim, if_rate, "auto-adjusting decimation for mode");
            if let Err(e) = state.frontend.set_decimation(auto_decim) {
                tracing::warn!("auto-decimation on mode switch failed: {e}");
            }
        }

        // Rebuild the RxVfo for the new demod's IF rate and bandwidth.
        if let Err(e) = rebuild_vfo_echoing(state, dsp_tx) {
            tracing::warn!("VFO rebuild on mode switch failed: {e}");
            let _ = dsp_tx.send(DspToUi::Error(format!("VFO rebuild failed: {e}")));
        }
        report_rate_and_span(state, dsp_tx);
        // The bandwidth was just reset to the new mode's default;
        // echo it so the Radio-panel row, status bar and spectrum
        // VFO width track the engine instead of keeping the old
        // mode's value whenever it happens to fall inside the new
        // range. Same echo `SetBandwidth` already emits. Per #697.
        let _ = dsp_tx.send(DspToUi::BandwidthChanged(state.channel.bandwidth));

        // Notify the UI of the mode transition (edge detection — only
        // when the mode actually changed so idempotent refreshes do not
        // trigger the transcript-session boundary logic).
        //
        // The UI layer's response to `DemodModeChanged` is to toggle
        // the transcription enable row off, which eventually drops
        // the transcription channel via `DisableTranscription`. That
        // round-trip is async — until it completes the DSP thread
        // would otherwise keep pushing post-switch audio into the old
        // session, violating the "band change = hard session
        // boundary" contract in the Auto Break design spec. Drop the
        // tap locally FIRST so no post-switch samples leak into the
        // old backend, then notify the UI. The UI's eventual
        // `DisableTranscription` is idempotent on an already-cleared
        // tap.
        // Pin the post-apply DSP state so we can confirm the
        // mode + bandwidth + IF rate the engine actually
        // committed to. Pairs with the DSP_APPLY_REQUEST log
        // above for diagnose-from-log. Note: bandwidth has
        // just been reset to the new mode's default; an
        // upcoming SetBandwidth from the UI / recorder will
        // override it with the desired value.
        tracing::info!(
            target: "set_demod_mode",
            applied_mode = ?mode,
            applied_bandwidth_hz = state.channel.bandwidth,
            applied_if_sample_rate = state.radio.demod_config().if_sample_rate,
            "DSP_APPLIED"
        );
        if old_mode != mode {
            reset_mode_session_boundaries(state, dsp_tx, mode);
        }
    }
}
/// Hard session-boundary reset for an actual mode transition in
/// [`handle_set_demod_mode`]: drop the transcription and generic
/// audio taps locally FIRST (before the UI round-trip), reset the
/// squelch/CTCSS/voice-squelch edge trackers to the rebuilt AF
/// chain's state, then notify the UI. Split out per the 50-NLOC
/// gate (#816 PR B).
fn reset_mode_session_boundaries(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    mode: DemodMode,
) {
    transcription::cut(state, activity_log::MODE_CHANGED);
    // Same hard-boundary treatment for the generic
    // audio tap. A recognizer session downstream
    // treats every mode change as an utterance
    // boundary — letting post-switch
    // audio leak into the old session until the
    // UI round-trip sends DisableAudioTap would
    // corrupt the transcript across the mode
    // transition. Per CodeRabbit round 1 on PR
    // #349.
    state.audio_tap.tx = None;
    // Reset the decimation phase so a subsequent
    // EnableAudioTap starts at a clean 3:1
    // alignment instead of carrying a stale phase
    // from before the mode switch.
    state.audio_tap.phase = 0;
    state.scan.squelch = sdr_scanner::SquelchState::Closed;
    // Mode switch rebuilds the AF chain + CTCSS
    // detector + voice squelch — edge trackers
    // must match the new closed state.
    log_gates(state);
    state.gates.ctcss_was_sustained = false;
    // Voice squelch reset to closed in an active
    // mode; in Off mode it's still "open" so the
    // tracker should track whatever the AF chain
    // reports after the rebuild. Simpler to just
    // snapshot it here and let the next process
    // iteration emit an edge if anything changed.
    state.gates.voice_squelch_was_open = state.radio.voice_squelch_open();
    let _ = dsp_tx.send(DspToUi::DemodModeChanged(mode));
}

/// Handler for `UiToDsp::SetBandwidth`, extracted from `handle_command`
/// (#816 PR B).
pub(super) fn handle_set_bandwidth(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    requested: f64,
) {
    // A demodulator can ignore SetBandwidth, but the VFO filters IQ
    // upstream. Never let a stale UI command narrow a locked passband.
    let bw = effective_bandwidth(state, requested);
    // INFO-level so silent-fail demod regressions can be diagnosed
    // by grepping the log alone. Pairs with `tune_to_target`'s
    // TUNE_REQUEST line on the UI side.
    tracing::info!(target: "set_bandwidth", requested_hz = requested, "DSP_APPLY_REQUEST");
    on_tune_change(state);
    // Update the VFO channel filter first; only persist on success.
    if let Some(vfo) = &mut state.channel.vfo {
        match vfo.set_bandwidth(bw) {
            Ok(()) => state.channel.bandwidth = bw,
            Err(e) => {
                tracing::warn!("VFO bandwidth update failed: {e}");
                let _ = dsp_tx.send(DspToUi::Error(format!("Bandwidth failed: {e}")));
            }
        }
    } else {
        state.channel.bandwidth = bw;
    }
    // Also pass to the radio module (some demods use it internally).
    state.radio.set_bandwidth(bw);
    // Companion log to DSP_APPLY_REQUEST above. If `requested`
    // and `applied` differ, the VFO clamped the value to its
    // valid range — visible from a single line.
    tracing::info!(
        target: "set_bandwidth",
        requested_hz = requested,
        applied_hz = state.channel.bandwidth,
        "DSP_APPLIED"
    );
    // Notify UI so widgets that initiate bandwidth changes
    // via a different path (VFO drag handles on the
    // spectrum) can reflect the new value in the Radio
    // panel's bandwidth spin row. The `bandwidth_row`'s
    // own `set_value` path guards against feedback loops
    // via a `suppress_notify` flag on the UI side.
    let _ = dsp_tx.send(DspToUi::BandwidthChanged(state.channel.bandwidth));
}

pub(super) fn effective_bandwidth(state: &DspState, requested: f64) -> f64 {
    bandwidth_for_mode(state.radio.demod_config(), requested)
}

pub(super) fn bandwidth_for_mode(config: &sdr_radio::demod::DemodConfig, requested: f64) -> f64 {
    if config.bandwidth_locked {
        config.default_bandwidth
    } else {
        requested
    }
}

/// Handle `UiToDsp::SetSquelch`.
pub(super) fn handle_set_squelch(state: &mut DspState, level: f32) {
    tracing::debug!(squelch_db = level, "set squelch level");
    state.radio.set_squelch(level);
}

/// Handle `UiToDsp::SetSquelchEnabled`.
pub(super) fn handle_set_squelch_enabled(state: &mut DspState, enabled: bool) {
    tracing::debug!(enabled, "set squelch enabled");
    state.radio.set_squelch_enabled(enabled);
}

/// Handle `UiToDsp::SetAutoSquelch`.
pub(super) fn handle_set_auto_squelch(state: &mut DspState, enabled: bool) {
    tracing::debug!(enabled, "set auto-squelch");
    state.radio.set_auto_squelch_enabled(enabled);
}

/// Handle `UiToDsp::SetDeemphasis`.
pub(super) fn handle_set_deemphasis(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    mode: sdr_radio::DeemphasisMode,
) {
    tracing::debug!(?mode, "set deemphasis");
    if let Err(e) = state.radio.set_deemp_mode(mode) {
        tracing::warn!("set deemphasis failed: {e}");
        let _ = dsp_tx.send(DspToUi::Error(format!("Deemphasis failed: {e}")));
    }
}

/// Handle `UiToDsp::SetNbEnabled`.
pub(super) fn handle_set_nb_enabled(state: &mut DspState, enabled: bool) {
    tracing::debug!(enabled, "set noise blanker");
    state.radio.set_nb_enabled(enabled);
}

/// Handle `UiToDsp::SetFmIfNrEnabled`.
pub(super) fn handle_set_fm_if_nr_enabled(state: &mut DspState, enabled: bool) {
    tracing::debug!(enabled, "set FM IF NR");
    state.radio.set_fm_if_nr_enabled(enabled);
}

/// Handle `UiToDsp::SetNbLevel`.
pub(super) fn handle_set_nb_level(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    level: f32,
) {
    tracing::debug!(level, "set noise blanker level");
    if let Err(e) = state.radio.if_chain_mut().set_nb_level(level) {
        tracing::warn!("set NB level failed: {e}");
        let _ = dsp_tx.send(DspToUi::Error(format!("NB level failed: {e}")));
    }
}

/// Handle `UiToDsp::SetWfmStereo`.
pub(super) fn handle_set_wfm_stereo(state: &mut DspState, enabled: bool) {
    tracing::debug!(enabled, "set WFM stereo");
    state.radio.set_wfm_stereo(enabled);
}

/// Handle `UiToDsp::SetHighPass`.
pub(super) fn handle_set_high_pass(state: &mut DspState, enabled: bool) {
    tracing::debug!(enabled, "set high-pass filter");
    state.radio.set_high_pass_enabled(enabled);
}

/// Handle `UiToDsp::SetNotchEnabled`.
pub(super) fn handle_set_notch_enabled(state: &mut DspState, enabled: bool) {
    tracing::debug!(enabled, "set notch filter");
    state.radio.set_notch_enabled(enabled);
}

/// Handle `UiToDsp::SetNotchFrequency`.
pub(super) fn handle_set_notch_frequency(state: &mut DspState, freq: f32) {
    tracing::debug!(freq, "set notch frequency");
    state.radio.set_notch_frequency(freq);
}

/// Handle `UiToDsp::SetCtcssMode`.
pub(super) fn handle_set_ctcss_mode(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    mode: sdr_radio::af_chain::CtcssMode,
) {
    tracing::debug!(?mode, "set CTCSS mode");
    if let Err(e) = state.radio.set_ctcss_mode(mode) {
        tracing::warn!("CTCSS mode set failed: {e}");
        let _ = dsp_tx.send(DspToUi::Error(format!("CTCSS mode failed: {e}")));
    }
}

/// Handle `UiToDsp::SetCtcssThreshold`.
pub(super) fn handle_set_ctcss_threshold(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    threshold: f32,
) {
    tracing::debug!(threshold, "set CTCSS threshold");
    if let Err(e) = state.radio.set_ctcss_threshold(threshold) {
        tracing::warn!("CTCSS threshold set failed: {e}");
        let _ = dsp_tx.send(DspToUi::Error(format!("CTCSS threshold failed: {e}")));
    }
}

/// Handle `UiToDsp::SetVoiceSquelchMode`.
pub(super) fn handle_set_voice_squelch_mode(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    mode: sdr_dsp::voice_squelch::VoiceSquelchMode,
) {
    tracing::debug!(?mode, "set voice squelch mode");
    if let Err(e) = state.radio.set_voice_squelch_mode(mode) {
        tracing::warn!("voice squelch mode set failed: {e}");
        let _ = dsp_tx.send(DspToUi::Error(format!("Voice squelch failed: {e}")));
    }
}

/// Handle `UiToDsp::SetVoiceSquelchThreshold`.
pub(super) fn handle_set_voice_squelch_threshold(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    threshold: f32,
) {
    tracing::debug!(threshold, "set voice squelch threshold");
    if let Err(e) = state.radio.set_voice_squelch_threshold(threshold) {
        tracing::warn!("voice squelch threshold set failed: {e}");
        let _ = dsp_tx.send(DspToUi::Error(format!(
            "Voice squelch threshold failed: {e}"
        )));
    }
}
