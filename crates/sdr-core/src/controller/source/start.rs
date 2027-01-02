//! Play and Stop.

use super::{
    AudioSinkType, DspState, DspToUi, Ended, LockDecimation, NetworkSinkStatus, Source,
    acars_lock_rate_hz, apply_acars_geometry, auto_decimation_ratio, bias, log, mpsc, open_source,
    report_rate_and_span, restore_pre_lock_geometry, stop_source,
};

/// Handler for `UiToDsp::Start`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_start(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    if state.running {
        tracing::warn!("start requested but already running");
        return;
    }
    tracing::info!("starting DSP pipeline");
    state.diag.audio_frames_written = 0;
    state.diag.iq_samples_read = 0;
    state.diag.log_at = std::time::Instant::now();
    log::opening(state, log::PLAY);
    match open_source(state, dsp_tx) {
        Ok(()) => {
            start_audio_sink(state, dsp_tx);
            state.running = true;
            tracing::info!("DSP pipeline started");

            if !reassert_acars_geometry_post_start(state, dsp_tx) {
                // Unrecoverable ACARS reassert failure — the source
                // was torn down; skip the Start success epilogue.
                return;
            }

            send_start_epilogue(state, dsp_tx);
        }
        Err(e) => {
            log::start_failed(state, &e);
            // A direct scheduled pass can be armed before opening the
            // source. This failure skips normal source-stop cleanup.
            if let Some(image) = &state.lrpt.image
                && image.awaiting_scheduled_rows()
            {
                image.reset_decoder();
            }
            if !bias::lost_told(state) {
                let _ = dsp_tx.send(DspToUi::Error(format!("Start failed: {e}")));
            }
            let _ = dsp_tx.send(DspToUi::SourceStopped(None));
        }
    }
}

/// Start the audio sink for [`handle_start`], discriminating the
/// error path by sink type so the network status row sees a real
/// `NetworkSinkStatus` event. Split out per the 50-NLOC gate
/// (#816 PR B).
pub(super) fn start_audio_sink(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    // Start the audio sink -- if it fails, log but continue
    // so the spectrum display still works. Discriminate the
    // error path by sink type so the network status row in
    // the UI sees a real `NetworkSinkStatus::Error` event
    // instead of a generic toast.
    let start_result = state.sink.slot.start();
    // Re-arm or latch the write path based on
    // the start outcome. See the
    // `sink.offline` docstring for the
    // full one-shot rationale — failed starts
    // must latch, otherwise the next DSP block
    // would re-fire the same terminal error
    // when `write_samples` hits the stopped
    // sink. Per CodeRabbit round 6 on PR #351.
    state.sink.offline = start_result.is_err();
    let is_network = matches!(state.sink.kind, AudioSinkType::Network);
    if let Err(e) = start_result {
        tracing::warn!(
            sink_type = ?state.sink.kind,
            "audio sink failed to start (spectrum still works): {e}"
        );
        if is_network {
            let _ = dsp_tx.send(DspToUi::NetworkSinkStatus(NetworkSinkStatus::Error {
                message: format!("{e}"),
            }));
        } else {
            let _ = dsp_tx.send(DspToUi::Error(format!("Audio output failed: {e}")));
        }
    } else if is_network {
        // Successful start of a network sink — this is the
        // moment the panel's status row should flip to
        // "Streaming to ...". Driving status from real
        // start/stop transitions (rather than the
        // sink-type swap) keeps the UI honest about what's
        // actually on the wire. Per CodeRabbit round 1 on
        // PR #351.
        let _ = dsp_tx.send(DspToUi::NetworkSinkStatus(NetworkSinkStatus::Active {
            endpoint: format!("{}:{}", state.sink.network_host, state.sink.network_port),
            protocol: state.sink.network_protocol,
        }));
    }
}

/// Post-Start ACARS geometry reassert for [`handle_start`] (epic
/// #474): `open_source` may have hardware-rounded the sample rate
/// and auto-selected decimation, both of which break the airband
/// lock's decim=1 contract. Returns `false` when an unrecoverable
/// double-failure tore the source down and the caller must skip the
/// Start epilogue. Split out per the 50-NLOC gate (#816 PR B).
fn reassert_acars_geometry_post_start(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
) -> bool {
    // ACARS bank coherence (epic #474). open_source
    // may have:
    //   - updated state.sample_rate to the hardware-
    //     rounded value, AND
    //   - auto-selected `frontend.set_decimation(>1)`
    //     based on the current demod IF (per the
    //     auto_decimation_ratio call inside the
    //     Start path).
    // The latter breaks the ACARS contract that the
    // tap reads post-IqFrontend IQ at SOURCE rate
    // (decim=1). Reassert the full airband geometry
    // via `apply_acars_geometry` so frontend decim,
    // rates.configured, rebuild_frontend,
    // rebuild_vfo, and on_tune_change all snap back
    // into the locked state. Then drop the bank for
    // lazy-rebuild at the now-coherent live rate.
    // Per CR rounds 4+8 on PR #584.
    if let Some(snapshot) = state.acars.pre_lock.as_mut() {
        // Without the lock, this Play would have replaced the stopped
        // frontend's ratio with the automatic one. Save that before the
        // reassert, whose failure path gives the snapshot back (#1219).
        let if_rate_hz = state.radio.demod_config().if_sample_rate;
        snapshot.frontend_decim = auto_decimation_ratio(snapshot.source_rate_hz, if_rate_hz);
        // Use the active region's center, not
        // the US-6 default — for non-US regions
        // the post-Start reassert would otherwise
        // retune to the wrong source center and
        // desynchronize channel geometry. Issue
        // #581 / CR round 1 on PR #593.
        let acars_center = state.acars.region.center_hz();
        // The receiver is open now, so its rate table is known. A lock
        // armed before Play could not see it and held the fixed rate.
        let acars_rate = acars_lock_rate_hz(state);
        match apply_acars_geometry(
            state,
            dsp_tx,
            acars_rate,
            acars_center,
            LockDecimation::Forced(crate::acars_airband_lock::ACARS_FRONTEND_DECIM),
        ) {
            Ok(()) => {
                state.acars.bank = None;
                state.acars.init_failed = false;
                state.acars.stats_emitted_at = std::time::Instant::now();
                // Writer thread auto-opens JSONL / UDP
                // on the next message based on the
                // config lock; no per-Start reopen
                // needed. Issue #596.
                tracing::debug!(
                    sample_rate = state.sample_rate,
                    center_freq = state.center_freq,
                    "ACARS geometry reasserted post-Start; bank lazy-rebuild pending"
                );
            }
            Err(err) => {
                return acars_reassert_failed(state, dsp_tx, err);
            }
        }
    }
    true
}

/// Failure path of [`reassert_acars_geometry_post_start`]: best-effort
/// restore of the live graph to the pre-engage snapshot; on a double
/// failure, patch in-memory state, tear the source down, and return
/// `false` so the caller skips the Start epilogue (CR round 10 on
/// PR #584). Split out per the 50-NLOC gate (#816 PR B).
fn acars_reassert_failed(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    err: crate::acars_airband_lock::AcarsEnableError,
) -> bool {
    // Reassertion failed. The DSP graph
    // is in an indeterminate state — the
    // partial mutation inside
    // `apply_acars_geometry` may have
    // already pushed source rate or
    // frontend toward airband before
    // returning Err, so we can't trust
    // the live pipeline matches anything
    // coherent.
    //
    // Best-effort: try to push the live
    // graph back to the snapshot tuning
    // via a second apply_acars_geometry
    // call. If that succeeds, the live
    // graph + controller state are both
    // at the user's pre-engage values
    // and we can continue running with
    // ACARS off. If it ALSO fails, the
    // graph is unrecoverable: tear down
    // the source so the user gets a
    // clean re-Start path. CR round 10
    // on PR #584.
    tracing::error!("ACARS geometry reassert failed post-Start: {err}");
    let snapshot_clone = state.acars.pre_lock.clone();
    let live_restore = match &snapshot_clone {
        Some(snap) => restore_pre_lock_geometry(state, dsp_tx, snap),
        None => Ok(()),
    };

    if let Err(restore_err) = &live_restore {
        // Live restore failed too. Patch
        // in-memory state from snapshot
        // anyway so rates.configured
        // reflects user intent for the
        // post-stop re-Start, even though
        // the current live graph won't
        // honor it. (apply_acars_geometry
        // may have left those fields
        // mid-update on its way to Err.)
        if let Some(snap) = &snapshot_clone {
            state.rates.configured = snap.source_rate_hz;
            state.center_freq = snap.center_freq_hz;
            state.channel.vfo_offset = snap.vfo_offset_hz;
        }
        tracing::error!("ACARS live-graph restore ALSO failed: {restore_err}");
    }

    state.acars.bank = None;
    state.acars.init_failed = false;
    state.acars.pre_lock = None;
    let _ = dsp_tx.send(DspToUi::AcarsEnabledChanged(Err(err)));
    // Also send a definitive Ok(false)
    // so the UI (which preserves state
    // on Err per CR round 1) snaps the
    // toggle off — same pattern as
    // cleanup's forced-off ack (round 7).
    let _ = dsp_tx.send(DspToUi::AcarsEnabledChanged(Ok(false)));

    if live_restore.is_err() {
        // Tear down the source so the
        // user gets a clean re-Start.
        // pre_lock is None at this point,
        // so cleanup()'s top-of-function
        // ACARS-disengage guard skips
        // (no infinite recursion through
        // handle_set_acars_enabled).
        tracing::error!("tearing down source after unrecoverable ACARS reassert failure");
        stop_source(state, dsp_tx, Ended::AcarsFailed);
        // Signal the caller to skip the Start
        // success epilogue (DisplayBandwidth /
        // DeviceInfo / GainList) on a controller
        // that's no longer running. CR round 11
        // on PR #584.
        return false;
    }
    true
}

/// What every successful start tells the UI, Play and the restart after a
/// source switch alike: the effective rate and the spectrum span, the
/// device name, the gain table and the rate list.
///
/// The open adopts the rate that the source settled on and chooses the
/// decimation for the mode, and says neither. Without the report here the
/// status bar keeps the rate from before the start (#1064).
pub(super) fn send_start_epilogue(state: &DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    report_rate_and_span(state, dsp_tx);
    send_started_device_info(state, dsp_tx);
}

/// Send the started source's display name, gain table, and
/// device-reported sample rates to the UI. The rate list lets the UI
/// swap its static per-device model for the firmware's actual table
/// (Airspy R2 and Mini report different lists). Per #848 phase 5.
pub(in crate::controller) fn send_started_device_info(
    state: &DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
) {
    if let Some(source) = &state.source {
        let _ = dsp_tx.send(DspToUi::DeviceInfo(source.name().to_string()));
        send_gain_list(source.as_ref(), state.source_id, dsp_tx);
        let rates = source.sample_rates().to_vec();
        if !rates.is_empty() {
            let _ = dsp_tx.send(DspToUi::SampleRateList {
                source_id: state.source_id,
                rates,
                current_hz: state.frontend.sample_rate(),
            });
        }
    }
}

/// Map the source's gain table (tenths of dB) to dB and emit
/// `GainList` when non-empty. Shared by the Start epilogue and the
/// post-switch restart (CR on PR #842).
fn send_gain_list(
    source: &dyn Source,
    source_id: crate::messages::SourceSelectionId,
    dsp_tx: &mpsc::Sender<DspToUi>,
) {
    let gains: Vec<f64> = source
        .gains()
        .iter()
        .map(|&g| f64::from(g) / 10.0) // tenths of dB → dB
        .collect();
    if !gains.is_empty() {
        let _ = dsp_tx.send(DspToUi::GainList { source_id, gains });
    }
}

/// Handler for `UiToDsp::Stop`, extracted from `handle_command`
/// (#816 PR B). The end of the app stops a source that plays in the same way.
pub(in crate::controller) fn handle_stop(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    reason: Ended,
) {
    if !state.running {
        tracing::warn!("stop requested but not running");
        return;
    }
    tracing::info!("stopping DSP pipeline");
    // Disconnect transcription tap so the worker stops receiving audio.
    super::stop_transcription(state);
    // Same treatment for the generic audio tap — the DSP pipeline
    // is tearing down and any registered FFI consumer is about to
    // see a `Disconnected` on their next pull regardless.
    state.audio_tap.tx = None;
    // `cleanup` now emits `NetworkSinkStatus::Inactive` itself
    // when the active sink was Network — same path used by the
    // file-EOF, fatal-source-error, and source-type restart
    // sites so every real stop transition reports Inactive.
    stop_source(state, dsp_tx, reason);
}
