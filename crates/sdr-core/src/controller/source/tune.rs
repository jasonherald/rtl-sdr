//! Tuning: manual, WEFAX and satellite tunes, the VFO offset and the
//! converter offset.

use super::{
    DspState, DspToUi, Ended, RtlTcpConnectionState, SatelliteTuneError, SourceType, WefaxHandoff,
    acars_lock_rejects_geometry_change, bias, log, mpsc, on_tune_change, stop_source,
    vfo_reachable_offset_hz,
};
use crate::controller::refused;
use crate::controller::scanner::log::shared::millis;
use sdr_types::{GainState, SourceError};

/// Whether `error` from a change to the receiver says that an Airspy has
/// no usable stream left: its rollback failed, it was unplugged, or its
/// stream is gone and it answers that it is not running.
///
/// The rule is the Airspy's. From another source "not running" can name
/// a state that passes: an `rtl_tcp` client gives it to a live tune while
/// it has no connection.
pub(in crate::controller) fn airspy_stream_lost(
    source_type: SourceType,
    error: &sdr_types::SourceError,
) -> bool {
    source_type == SourceType::Airspy
        && matches!(
            error,
            sdr_types::SourceError::TuneRestoreFailed { .. }
                | sdr_types::SourceError::Disconnected { .. }
                | sdr_types::SourceError::NotRunning
        )
}

/// `error` as a sentence of its own.
pub(in crate::controller) fn sentence(error: &SourceError) -> String {
    capitalized(&error.to_string())
}

/// Why, as the sentence after one that says what failed.
pub(in crate::controller) fn reason(error: &SourceError) -> String {
    match error {
        SourceError::NotRunning => "The receiver is not running".into(),
        _ => capitalized(&error.cause()),
    }
}

fn capitalized(text: &str) -> String {
    let mut rest = text.chars();
    let first = rest.next().map(|first| first.to_uppercase().to_string());
    first.unwrap_or_default() + rest.as_str()
}

/// The commands that write another setting too: the gain after direct
/// sampling, and the tune under a converter.
pub(in crate::controller) const DIRECT_SAMPLING: &str = "Direct sampling";
const CONVERTER_OFFSET: &str = "Converter offset";

/// What the user reads when a setting was not taken. A failed gain or rate,
/// and a failed restore, say themselves what failed. The command stands
/// before that only if it was for another setting. So does the tune of a
/// changed converter offset. Of every other error `{what} failed` is said,
/// and only the cause of the error follows.
pub(in crate::controller) fn refusal(what: &str, error: &SourceError) -> String {
    let named = match what {
        DIRECT_SAMPLING | CONVERTER_OFFSET => format!("{what}: {error}"),
        _ => sentence(error),
    };
    match error {
        SourceError::Gain {
            state: GainState::Unknown,
            ..
        } => format!("{named}. The receiver's gain is unknown"),
        SourceError::Gain { .. }
        | SourceError::SampleRate { .. }
        | SourceError::TuneRestoreFailed { .. } => named,
        SourceError::TuneFailed(_) if what == CONVERTER_OFFSET => named,
        _ => format!("{what} failed: {}", error.cause()),
    }
}

/// A change that the receiver refused. An Airspy's failed rollback or
/// worker exit, and any receiver's unplug, leave no usable stream: stop
/// before queued commands can act on a source with an unknown tune or
/// rate. The text is that of [`refusal`], but a lost connection has a
/// message of its own.
pub(in crate::controller) fn change_failed(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    what: &str,
    error: &sdr_types::SourceError,
) {
    tracing::warn!("{what} failed: {error}");
    let ended = matches!(error, sdr_types::SourceError::Disconnected { .. })
        || airspy_stream_lost(state.source_type, error);
    if ended {
        bias::stop_after(state, tx, error);
    }
    if !bias::lost_told(state) {
        let _ = tx.send(DspToUi::Error(refusal(what, error)));
    }
}

fn reject_tune(state: &DspState, tx: &mpsc::Sender<DspToUi>, id: u64, freq: f64) {
    let _ = tx.send(DspToUi::TuneResult {
        id,
        result: Err(crate::messages::TuneRejection {
            requested_hz: freq,
            center_hz: state.center_freq,
            vfo_hz: state.channel.vfo_offset,
        }),
    });
}

/// The local RTL driver can lose its center on a failed write. Its live
/// tune restores the old center before returning a recoverable error.
/// Keep the queued tune path for `rtl_tcp`, even during reconnection.
fn apply_manual_center(state: &mut DspState, freq: f64) -> Result<(), sdr_types::SourceError> {
    tracing::info!(target: "tune", requested_hz = freq, "DSP_APPLY_REQUEST");
    let asked = (state.clock)();
    if let Some(source) = &mut state.source {
        if state.running && state.source_type == SourceType::RtlSdr {
            source.tune_now(freq)?;
        } else {
            source.tune(freq)?;
        }
    }
    let took_ms = millis((state.clock)(), asked);
    commit_center_tune(state, freq);
    tracing::info!(target: "tune", applied_hz = state.center_freq, took_ms, "DSP_APPLIED");
    Ok(())
}

/// Keep the last accepted center and VFO on refusal. Otherwise retrying
/// the same frequency can carry the old station's tone into the new one.
pub(in crate::controller) fn handle_tune(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    id: u64,
    freq: f64,
) {
    if acars_lock_rejects_geometry_change(state, dsp_tx, "Tune") {
        reject_tune(state, dsp_tx, id, freq);
        return;
    }
    if super::cluster::range_active(state) {
        // Take the new frequency directly. Restoring the parked center first
        // would add a redundant write that could itself lose the receiver.
        if let Err(error) = super::cluster::manual_tune(state, dsp_tx, freq) {
            reject_tune(state, dsp_tx, id, freq);
            if !bias::lost_told(state) {
                let _ = dsp_tx.send(DspToUi::Error(format!("Tune failed: {error}")));
            }
            return;
        }
    } else if let Err(e) = apply_manual_center(state, freq) {
        reject_tune(state, dsp_tx, id, freq);
        if state.source_type == SourceType::RtlSdr
            && matches!(e, sdr_types::SourceError::TuneRestoreFailed { .. })
        {
            stop_source(state, dsp_tx, Ended::ChangeFailed);
        }
        change_failed(state, dsp_tx, "Tune", &e);
        return;
    }
    let _ = dsp_tx.send(DspToUi::TuneResult { id, result: Ok(()) });
}

/// A single pass must not count a queued tune, an untunable input, or
/// a listen-only session as a channel visit. Leave other owners alone.
#[allow(
    clippy::cast_precision_loss,
    reason = "WEFAX station frequencies are below 2^53 Hz"
)]
pub(in crate::controller) fn handle_wefax_tune(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    id: u64,
    freq_hz: u64,
) {
    const WEFAX_TUNE: &str = "TryWefaxTune";
    let mut lost_tune = false;
    let mut told = false;
    let result = if state.scanner_active() || state.wefax.handoff.is_some() {
        refused::debug(WEFAX_TUNE, refused::RECEIVER_IN_USE);
        Err("Receiver in use".into())
    } else if matches!(state.source_type, SourceType::File | SourceType::Network) {
        refused::debug(WEFAX_TUNE, refused::SOURCE_UNSUITABLE);
        Err("Choose a tunable source".into())
    } else {
        try_live_tune(state, dsp_tx, freq_hz as f64).map_err(|error| {
            lost_tune = error.stops_playback();
            told = error.already_told();
            match error {
                SatelliteTuneError::Source(e) => sentence(&e),
                SatelliteTuneError::Stopped => "Playback stopped".into(),
                other => other.to_string(),
            }
        })
    };
    let _ = dsp_tx.send(DspToUi::WefaxTuneResult { id, result, told });
    if lost_tune {
        stop_source(state, dsp_tx, Ended::ChangeFailed);
    }
}

/// A failed rollback leaves the receiver on an unknown frequency. Report
/// both errors, then stop before more samples can corrupt the chart.
pub(in crate::controller) fn handle_satellite_tune(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    freq: f64,
) {
    let result = try_live_tune(state, dsp_tx, freq);
    if result.is_ok() {
        state.wefax.handoff = Some(WefaxHandoff::Tuned);
    }
    let lost_tune = result
        .as_ref()
        .is_err_and(SatelliteTuneError::stops_playback);
    let _ = dsp_tx.send(DspToUi::SatelliteTuneResult(result));
    if lost_tune && state.running {
        stop_source(state, dsp_tx, Ended::ChangeFailed);
    }
}

/// A rejected return tune would leave the receiver on the satellite
/// channel. Stop before WEFAX can resume and let `SourceStopped` restore
/// the saved settings for the next start.
pub(in crate::controller) fn handle_satellite_restore(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    freq: f64,
) {
    if state.wefax.handoff.is_none() {
        // Source cleanup already retired this pass.
        refused::debug("RestoreSatelliteTune", refused::NO_SATELLITE_PASS);
        return;
    }
    match try_live_tune(state, dsp_tx, freq) {
        Ok(()) => {
            state.wefax.handoff = None;
            let _ = dsp_tx.send(DspToUi::SatelliteTuneRestored);
        }
        Err(SatelliteTuneError::Source(
            sdr_types::SourceError::NotRunning | sdr_types::SourceError::Io(_),
        )) if queue_reconnect_restore(state, freq) => {}
        Err(error) => {
            if !error.already_told() {
                let cause = error.cause();
                // The text of a refused range is a sentence.
                let cause = cause.trim_end_matches('.');
                let _ = dsp_tx.send(DspToUi::Error(format!(
                    "Could not restore {freq} Hz after the satellite pass: {cause}. Playback stopped."
                )));
            }
            stop_source(state, dsp_tx, Ended::ChangeFailed);
        }
    }
}

/// Preserve the original frequency in the `rtl_tcp` replay cache during
/// backoff or a broken live write. The manager stays running, and the
/// next connected poll requires a successful live write before release.
fn queue_reconnect_restore(state: &mut DspState, freq: f64) -> bool {
    let Some(source) = state.source.as_mut() else {
        return false;
    };
    let retryable = source.rtl_tcp_connection_state().is_some_and(|connection| {
        connection.is_in_progress()
            || connection.needs_user_action()
            || matches!(
                connection,
                RtlTcpConnectionState::Connected {
                    granted_role: None | Some(true),
                    ..
                }
            )
    });
    if !retryable || source.tune(freq).is_err() {
        return false;
    }
    state.wefax.handoff = Some(WefaxHandoff::Reconnecting(freq));
    true
}

/// Take the receiver to `freq`, and report a lost connection here: the
/// reply that carries it has no text for the user
/// ([`SatelliteTuneError::already_told`]).
fn try_live_tune(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    freq: f64,
) -> Result<(), SatelliteTuneError> {
    let asked = log::ask(state);
    let result = live_tune(state, dsp_tx, freq);
    if asked.is_some() {
        let cause = result.as_ref().err().map(ToString::to_string);
        let outcome = if cause.is_some() {
            log::REFUSED
        } else {
            log::tuner_outcome(state.source_type, Some(&Ok(())))
        };
        let center_hz = (outcome == log::ACCEPTED).then_some(state.center_freq);
        let line = log::Setting {
            name: "center_hz",
            requested: &freq,
            in_force: center_hz.as_ref().map(|hz| hz as &dyn tracing::Value),
            outcome,
            cause: cause.as_ref().map(|cause| cause as &dyn tracing::Value),
        };
        log::answered(state, asked, &line);
    }
    if let Err(SatelliteTuneError::Source(error)) = &result {
        bias::report_if_lost(state, dsp_tx, error);
    }
    result
}

/// Commit either direction of the handoff only after the source accepts
/// it. A failed takeover leaves the current chart, VFO and tune intact.
fn live_tune(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    freq: f64,
) -> Result<(), SatelliteTuneError> {
    if !state.running {
        return Err(SatelliteTuneError::Stopped);
    }
    if state.acars.pre_lock.is_some() || state.orbcomm.pre_decim.is_some() {
        return Err(SatelliteTuneError::Locked);
    }
    let source = state.source.as_mut().ok_or(SatelliteTuneError::NoSource)?;
    if state.scan.cluster.is_some() && state.source_type == SourceType::RtlSdr {
        // A rejected hardware write may restore the old frequency with a
        // new stream. A previously confirmed call cannot cross that gap.
        let before = source.read_segment();
        if let Err(error) = source.tune_fresh(freq) {
            if before != source.read_segment() {
                super::cluster::interrupted(state, dsp_tx, &error)?;
            }
            return Err(error.into());
        }
    } else if let Err(error) = source.tune_now(freq) {
        // A rejected Airspy handoff may have restarted the stream
        // at the previous center. Its loss counters can be unchanged.
        if state.scan.cluster.is_some() {
            super::cluster::interrupted(state, dsp_tx, &error)?;
        }
        return Err(error.into());
    }
    super::cluster::retire(state, dsp_tx, super::scanner::log::LIVE_TUNE);
    // Manual WEFAX can coexist with an already active scanner. Stop
    // its dwell timer before another hop can supersede the pass tune.
    if state.scan.scanner.is_enabled() {
        super::scanner::stop_scan(state, dsp_tx, super::scanner::log::LIVE_TUNE);
    }
    // A handoff starts a new chart even if the station did not change.
    super::reset_wefax_decoder(state);
    if commit_center_tune(state, freq) {
        let _ = dsp_tx.send(DspToUi::VfoOffsetAdjusted(0.0));
    }
    Ok(())
}

/// Tone windows, voice holds and fax phasing belong to the received
/// station. Compare applied values so repeated commands, clamped offsets
/// and recentering on the same carrier preserve that history.
pub(super) fn reset_if_retuned(state: &mut DspState, previous_hz: f64, applied_hz: f64) {
    if (applied_hz - previous_hz).abs() > f64::EPSILON {
        state.radio.af_chain_mut().reset_squelch_history();
        if state.wefax.decoder.is_some() {
            super::reset_wefax_decoder(state);
        }
    }
}

/// A center tune clears the old VFO. Return whether a nonzero offset
/// changed so automatic callers can report it separately from UI replies.
pub(in crate::controller) fn commit_center_tune(state: &mut DspState, freq: f64) -> bool {
    reset_if_retuned(state, state.center_freq + state.channel.vfo_offset, freq);
    on_tune_change(state);
    if state.center_freq.to_bits() != freq.to_bits() {
        if state.scan.scanner.is_enabled() {
            // After a long muted probe, the DC estimate from the previous
            // carrier can open the next bookmark past its 30 ms settle.
            state.frontend.reset_stream();
        } else {
            state.frontend.reset_fft_accumulation();
        }
    }
    state.center_freq = freq;
    // No explicit Orbcomm invalidation needed here (issue #865, CR
    // round 1) — `orbcomm_decode_tap` self-checks its tracked
    // geometry against the live `state.center_freq` every call and
    // rebuilds on a mismatch.
    if state.channel.vfo_offset == 0.0 {
        return false;
    }
    state.channel.vfo_offset = 0.0;
    if let Some(vfo) = &mut state.channel.vfo {
        vfo.set_offset(0.0);
    }
    true
}

/// Handler for `UiToDsp::SetVfoOffset`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_set_vfo_offset(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    offset: f64,
) {
    if acars_lock_rejects_geometry_change(state, dsp_tx, "SetVfoOffset") {
        return;
    }
    // Expanded tracing for the #337 click-to-tune-no-audio
    // investigation: the #337 hypotheses point at a
    // display-span vs. VFO-input-sample-rate mismatch
    // (decim > 1) and/or clicks landing outside the AA-
    // filter-safe subset, so surface BOTH rates + whether
    // the VFO chain exists so the next smoke-test trace
    // shows the offset's relationship to the filterable
    // range at a glance.
    let raw_rate = state.frontend.sample_rate();
    let effective_rate = state.frontend.effective_sample_rate();
    let vfo_exists = state.channel.vfo.is_some();
    // The spectrum spans the RAW rate but the VFO mixes at the
    // post-decimation rate: an offset beyond ±effective/2
    // wraps (`hz_to_rads` aliases it) and the user hears a
    // different station than the readout claims — the #337
    // symptom. Clamp to the reachable span and echo the
    // clamped value so every readout agrees (#699).
    let reachable = vfo_reachable_offset_hz(effective_rate);
    let clamped = offset.clamp(-reachable, reachable);
    if (clamped - offset).abs() > f64::EPSILON {
        tracing::warn!(
            requested_hz = offset,
            clamped_hz = clamped,
            effective_sample_rate_hz = effective_rate,
            "VFO offset outside ±effective/2; clamped"
        );
    }
    let offset = clamped;
    tracing::debug!(
        offset_hz = offset,
        raw_sample_rate_hz = raw_rate,
        effective_sample_rate_hz = effective_rate,
        vfo_exists,
        "set VFO offset"
    );
    reset_if_retuned(state, state.channel.vfo_offset, offset);
    state.channel.vfo_offset = offset;
    if let Some(vfo) = &mut state.channel.vfo {
        vfo.set_offset(offset);
    }
}

/// Handler for `UiToDsp::SetConverterOffset` (#848 phase 4). Persist
/// to state first (so a dispatch with no live source is replayed on
/// the next open via the pre-start settings), then forward to the
/// live source, which retunes at the unchanged display frequency.
pub(in crate::controller) fn handle_set_converter_offset(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    offset_hz: f64,
) {
    let asked = (state.clock)();
    let previous_offset_hz = state.converter_offset_hz;
    state.converter_offset_hz = offset_hz;
    let source = state.source.as_mut();
    let answer = source.map(|source| source.set_converter_offset(offset_hz));
    let took_ms = millis((state.clock)(), asked);
    let outcome = log::tuner_outcome(state.source_type, answer.as_ref());
    tracing::info!(offset_hz, outcome, took_ms, "set converter offset");
    if let Some(Err(e)) = answer {
        // The source rolled back to its previous offset — mirror
        // that here, or the pre-start replay would retry the
        // rejected configuration on every later open. Per CR
        // round 4 on PR #851.
        state.converter_offset_hz = previous_offset_hz;
        change_failed(state, dsp_tx, CONVERTER_OFFSET, &e);
    } else {
        reset_if_retuned(state, previous_offset_hz, offset_hz);
        if previous_offset_hz.to_bits() != offset_hz.to_bits() {
            state.frontend.reset_fft_accumulation();
        }
    }
    let _ = dsp_tx.send(DspToUi::ConverterOffsetApplied {
        requested_hz: offset_hz,
        active_hz: state.converter_offset_hz,
    });
}
