//! Source teardown: stopping the receiver and resetting the decoders
//! that must not carry state from one session or pass into the next.

use super::{
    AudioSinkType, DspState, DspToUi, NetworkSinkStatus, SstvPassStats, WefaxHandoff, acars,
    activity_log, bias, cluster, health, mpsc, orbcomm, source, stop_any_recording,
};

/// Detach exactly once, whether source stop or scheduled LOS arrives first.
pub(super) fn finish_lrpt_image(state: &mut DspState) -> Option<sdr_radio::lrpt_image::LrptImage> {
    if let Some(decoder) = state.lrpt.decoder.as_mut() {
        decoder.flush_pending_lines();
    }
    state
        .lrpt
        .image
        .as_ref()
        // A fatal read can follow the accepted tune before GTK starts
        // the pass. The old canvas must never be exported as this pass.
        .filter(|_| matches!(state.wefax.handoff, None | Some(WefaxHandoff::Lrpt)))
        .and_then(sdr_radio::lrpt_image::LrptImage::take_for_export)
}

pub(super) fn stop_source(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    reason: source::Ended,
) {
    let image = finish_lrpt_image(state);
    cleanup(state, dsp_tx, reason);
    state.running = false;
    let _ = dsp_tx.send(DspToUi::SourceStopped(image));
}

/// Stop the source and release resources.
pub(super) fn cleanup(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, reason: source::Ended) {
    // The end of a session, however it stopped: this also clears what the
    // next one must not be compared with.
    health::stop(state);
    super::scanner::log::source_stopped(state);
    cluster::retire(state, dsp_tx, super::scanner::log::SOURCE_STOPPED);
    // A channel's own voice squelch stays in force: the scanner stays on that
    // channel across Stop and Play and across a source switch. The end of the
    // scan clears it.
    // Stop recordings FIRST (Drop patches the WAV header sizes) and tell
    // the UI via `AudioRecordingStopped` / `IqRecordingStopped` so its
    // recording-active flags clear — `SourceStopped` alone does not.
    // The ACARS disengage below refuses to change geometry while an IQ
    // writer is open (#695), and cleanup is the one path that must
    // always get through — the recording is ending anyway.
    if stop_any_recording(state, dsp_tx) {
        tracing::info!("recording finalized on cleanup");
    }

    // Before the source stops, while a live retune is still possible.
    let ended = activity_log::with_source(reason);
    force_acars_off(state, dsp_tx, ended);

    // Orbcomm teardown (issue #865, CR round 2). Unlike `acars.region`
    // (a config preference), `orbcomm.enabled` is the actual on/off
    // toggle — force it off on every source stop, routed through the
    // release of the command so the bank/latch/geometry clear and the
    // `OrbcommEnabledChanged(false)` ack live in exactly one place
    // and the UI toggle can't stay latched on across a Stop.
    orbcomm::disengage_orbcomm(state, dsp_tx, ended);

    bias::release_unidentified_rtl(state, dsp_tx);
    let receiver = bias::receiver_label(state);
    let lost = bias::Lost::of(state);
    let stopping = (state.clock)();
    if let Some(source) = &mut state.source {
        bias::stop(&mut state.bias, source.as_mut(), dsp_tx, &receiver, lost);
    }
    // The final session total can include overruns after the WAV closed.
    let final_loss = state.source.as_ref().and_then(|source| source.iq_loss());
    let now = (state.clock)();
    state.iq_loss.observe(final_loss, dsp_tx, true, now);

    // Snapshot whether the network sink was active BEFORE we
    // stop it so the post-stop status emit reports the right
    // discriminant. Centralized here (rather than at each
    // caller) so file-EOF, fatal-source-error, and source-type
    // restart paths all emit the matching `Inactive` event
    // alongside the explicit `UiToDsp::Stop` path. Per
    // `CodeRabbit` round 6 on PR #351.
    let was_network_sink = matches!(state.sink.kind, AudioSinkType::Network);

    activity_log::ended(state, activity_log::Part::Audio, activity_log::SINK_STOPPED);
    // Stop the audio sink so it doesn't try to read stale data.
    if let Err(e) = state.sink.slot.stop() {
        tracing::debug!("audio sink stop: {e}");
    }

    if was_network_sink {
        let _ = dsp_tx.send(DspToUi::NetworkSinkStatus(NetworkSinkStatus::Inactive));
    }

    state.source = None;
    bias::selection_changed(state, dsp_tx);
    state.wefax.handoff = None;

    // Hard stream discontinuity — flush imaging-decoder state so
    // a subsequent Start can't bleed pre-stop accumulator / ready
    // lines / Viterbi traceback / image-assembler pixels into
    // the new session. Decoders themselves stay allocated so the
    // next Start doesn't pay re-init cost (filter taps,
    // resampler tables, FEC tables); only their in-flight
    // buffers get cleared. Cross-mode preservation (NFM → WFM →
    // NFM mid-pass) is a *soft* discontinuity and intentionally
    // stays untouched — the user keeps decoding the same pass.
    activity_log::images_ended(state, ended);
    reset_imaging_decoders(state);

    // (ACARS teardown happens at the TOP of this function via the
    // synthetic-disengage path, BEFORE source.stop, so the live
    // retune can run while the source is still active.)

    source::log::closed(state, reason, stopping, now);
}

/// Disengage ACARS while the source is still open, then clear its session.
/// `reason` is for the log.
fn force_acars_off(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, reason: &'static str) {
    // ACARS teardown (epic #474). MUST run BEFORE `source.stop()`
    // so the synthetic disengage can physically retune the live
    // source back to the user's pre-lock rate/center via
    // `apply_acars_geometry`. Without this, `Stop → Start` would
    // re-open at the airband-locked `rates.configured`
    // but with `acars.bank == None`, which makes
    // `process_iq_block`'s tap a permanent no-op until the user
    // toggles ACARS off and on again — the half-enabled state
    // CodeRabbit flagged on PR #584.
    //
    // Force-clear the ACARS session state after the call so a
    // disengage Err (rare) doesn't leave a stale snapshot
    // lingering across the source teardown. Use
    // `acars.pre_lock.is_some()` (the canonical "ACARS engaged"
    // signal); `acars.bank.is_some()` is too narrow because the
    // Start path intentionally invalidates the bank for the
    // lazy-rebuild window. CR round 5 on PR #584.
    let mut acars_forced_off = false;
    if state.acars.pre_lock.is_some() {
        // Cleanup is already tearing the source down, so
        // intentionally IGNORE any TeardownNeeded outcome from
        // the synthetic disengage — acting on it would recurse
        // back into cleanup. The outcome is unused here on
        // purpose; `let _ = ...` documents the intent. CR round 18.
        let _ = acars::disengage_acars(state, dsp_tx, reason);
        // If pre_lock is STILL Some after the call, the disengage
        // path Err'd (re-stashed the snapshot for retry).
        // handle_dsp_message in sdr-ui preserves AppState's
        // `acars_enabled` on Err — by design, since Err doesn't
        // disambiguate engage-vs-disengage failure (CR round 1).
        // But we ARE force-clearing the DSP-side session right
        // below, so we need a definitive Ok(false) ack to keep
        // the UI toggle in sync; otherwise the user is left with
        // a latched-on toggle they have to manually flip off.
        // CR round 7 on PR #584.
        //
        // ALSO: copy the snapshot's tuning back into the
        // controller's in-memory fields BEFORE force-clearing
        // it. The disengage Err path leaves the controller at
        // airband geometry (since apply_acars_geometry's restore
        // failed and the best-effort re-apply re-engages
        // airband). Without this restore, the next Start would
        // reopen at the airband-locked `rates.configured`
        // even though ACARS is now off. CR round 8 on PR #584.
        if let Some(snapshot) = state.acars.pre_lock.as_ref() {
            acars_forced_off = true;
            tracing::warn!(
                source_rate = snapshot.source_rate_hz,
                center = snapshot.center_freq_hz,
                vfo_offset = snapshot.vfo_offset_hz,
                "ACARS disengage Err'd during cleanup; restoring snapshot to \
                 controller state + forcing UI off via Ok(false) ack"
            );
            state.rates.configured = snapshot.source_rate_hz;
            state.center_freq = snapshot.center_freq_hz;
            state.channel.vfo_offset = snapshot.vfo_offset_hz;
            // sample_rate stays at whatever apply_acars_geometry
            // last wrote (likely the airband rate from the
            // best-effort re-engage). It'll be overwritten on
            // the next Start when open_source picks up
            // rates.configured. No live source means we
            // can't read back hardware rate here either way.
        }
    }
    // Writes only what a release that failed has left.
    activity_log::ended(state, activity_log::Part::Acars, reason);
    state.acars.bank = None;
    state.acars.init_failed = false;
    state.acars.pre_lock = None;
    if acars_forced_off {
        let _ = dsp_tx.send(DspToUi::AcarsEnabledChanged(Ok(false)));
    }
}

/// Flush APT and LRPT decoder state without dropping the
/// decoders themselves. Used by both [`cleanup`] (full source
/// stop) and the `UiToDsp::ResetImagingDecoders` handler
/// (between-pass reset for auto-record sessions where the
/// source stays open). Per issue #544.
///
/// What gets reset:
/// - `state.apt.decoder` — accumulator + ready queue + sync
///   tracker via [`sdr_dsp::AptDecoder::reset`]. The filter
///   taps and resampler tables stay allocated.
/// - `state.apt.mono_buf` — scratch buffer for the L+R downmix
///   (cleared, kept allocated).
/// - `state.apt.init_failed_at_rate` — clear the cached
///   per-rate init-failure memo so the next session retries
///   even if a previous attempt failed.
/// - `state.lrpt.decoder` — Viterbi traceback + ASM sync
///   window + RS path + image assembler via
///   [`sdr_radio::LrptDecoder::reset`]. If `reset` fails (the
///   demod rebuild it does internally is practically
///   unreachable), drop the decoder so the next tap call lazily
///   re-initialises.
/// - `state.lrpt.init_failed` — same rationale as the APT
///   memo.
pub(super) fn reset_imaging_decoders(state: &mut DspState) {
    if let Some(decoder) = state.apt.decoder.as_mut() {
        decoder.reset();
    }
    state.apt.mono_buf.clear();
    state.apt.init_failed_at_rate = None;

    if let Some(decoder) = state.lrpt.decoder.as_mut()
        && let Err(e) = decoder.reset()
    {
        tracing::warn!("LRPT decoder reset failed; dropping for re-init: {e}");
        state.lrpt.decoder = None;
    }
    // Clear the shared LRPT canvas directly rather than relying on the
    // decoder's reset to do it: `SetLrptDownlink` and the reset-Err
    // branch above leave `lrpt.decoder = None`, and a between-pass
    // reset then left pass 1's pixels for pass 2 to composite over —
    // the LOS PNG held both passes (#700). The handle itself survives
    // (the viewer holds a clone); only its pixels are wiped.
    if let Some(image) = state.lrpt.image.as_ref() {
        image.reset_decoder();
    }
    state.lrpt.init_failed = false;

    // SSTV decoder reset: drop and re-init on next tap call so
    // the next pass starts from a clean VIS-detection state.
    // Mirrors the LRPT `drop + None` approach — slowrx doesn't
    // expose a `reset()` method so we reconstruct lazily. The
    // `sstv.mono_buf` is left allocated (reused), and the
    // `sstv.init_failed_at_rate` memo is cleared so the next
    // source-start gets a fresh init attempt. Per epic #472.
    //
    // Clear the shared image handle so stale pixels from a
    // mid-image LOS don't bleed into the next pass's live
    // viewer. The handle survives here (the DSP tap re-uses it
    // across passes if the user keeps the source running);
    // only the in-flight buffer is wiped.
    if let Some(handle) = state.sstv.image.as_ref() {
        handle.discard_in_flight();
    }
    state.sstv.decoder = None;
    state.sstv.mono_buf.clear();
    state.sstv.init_failed_at_rate = None;
    // Per-pass SSTV diagnostic summary. Skip the log when the
    // pass produced no events — a no-op reset between two non-
    // SSTV passes (e.g. back-to-back LRPT recordings on a
    // shared SSTV-decoder lifecycle) shouldn't clutter the
    // trace with a "0 VIS / 0 images" line. Per #648.
    if state.sstv.pass_stats.saw_any_event() {
        // `stats` triggered `clippy::similar_names` against the
        // surrounding `state` binding — rename to `pass_stats` for
        // visual distinctness while keeping the access concise.
        // Per CI clippy round on PR #658.
        let pass_stats = &state.sstv.pass_stats;
        tracing::info!(
            vis_count = pass_stats.vis_count,
            vis_fallback_count = pass_stats.vis_fallback_count,
            sync_start_count = pass_stats.sync_start_count,
            image_complete_count = pass_stats.image_complete_count,
            noise_images_dropped = pass_stats.noise_images_dropped,
            lines_decoded = pass_stats.lines_decoded,
            "SSTV pass summary"
        );
    }
    state.sstv.pass_stats = SstvPassStats::default();

    reset_wefax_decoder(state);
}

/// Drop the partial chart and detector together. The next WEFAX block
/// starts a new acquisition, reusing the buffers and viewer handle.
pub(super) fn reset_wefax_decoder(state: &mut DspState) {
    if let Some(handle) = state.wefax.image.as_ref() {
        handle.clear();
    }
    state.wefax.decoder = None;
    state.wefax.mono_buf.clear();
    state.wefax.init_failed_at_rate = None;
    state.wefax.last_reported = None;
    // Presence detector shares the decoder's lifecycle (both are
    // lazily rebuilt at the same rate in `init_wefax_decoder`) so a
    // stale presence reading never carries across passes/channels.
    // Per #913.
    state.wefax.presence = None;
    state.wefax.channel_confirmed = false;
    state.wefax.presence_last = None;
}
