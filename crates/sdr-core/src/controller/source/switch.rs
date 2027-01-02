//! Change the source type, and restart playback on the new one.

use super::{
    AcarsHandlerOutcome, DspState, DspToUi, Ended, RtlTcpConnectionState, SourceType,
    apply_rate_to_frontend, bias, cleanup, log, mpsc, open_source, send_start_epilogue,
    start_audio_sink, stop_source,
};
use crate::controller::{acars, activity_log, orbcomm};

/// Handler for `UiToDsp::SetSourceType`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_set_source_type(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    source_type: SourceType,
) {
    tracing::info!(?source_type, "switching source type");
    let acars_outcome = auto_disable_acars_for_source_switch(state, dsp_tx, source_type);
    let was_running = state.running;
    if was_running {
        cleanup(state, dsp_tx, Ended::SourceSwitch);
        state.running = false;
    }
    // Honor TeardownNeeded from the auto-disable: if the
    // disengage hit double-failure AND we didn't already
    // tear down via the `was_running` branch above, do it
    // now. The `was_running` guard handles the common case
    // where ACARS is engaged on a live source — cleanup
    // already ran. The fallback is for an engaged-but-
    // somehow-not-running scenario (defensive, shouldn't
    // happen in practice). CR round 18.
    if matches!(acars_outcome, AcarsHandlerOutcome::TeardownNeeded) && !was_running {
        tracing::error!("ACARS auto-disable double-failure with !running; tearing down source");
        stop_source(state, dsp_tx, Ended::AcarsFailed);
    }
    // Live switches release the previous source's decimation lock in
    // cleanup. A stopped receiver can also have Orbcomm armed. Release
    // it before changing geometry, but keep a same-source lock intact.
    if state.source_type != source_type && state.orbcomm.pre_decim.is_some() {
        orbcomm::disengage_orbcomm(state, dsp_tx, activity_log::SOURCE_SWITCH);
    }
    state.source_type = source_type;
    super::gain::select_software_agc(state);
    // Choose the new source's preference before it opens. A follow-up
    // setter would start at the previous rate and interrupt RX again.
    if state.acars.pre_lock.is_none() && state.orbcomm.pre_decim.is_none() {
        state.rates.configured = if source_type == SourceType::Airspy {
            state
                .rates
                .airspy_hz
                .unwrap_or(sdr_source_airspy::DEFAULT_SAMPLE_RATES[0])
        } else {
            state.rates.rtl_hz
        };
        if !was_running {
            state.sample_rate = state.rates.configured;
            apply_rate_to_frontend(state, dsp_tx);
        }
    }
    bias::source_selected(state, dsp_tx);
    clear_stale_rtl_tcp_status(state, dsp_tx, source_type);
    // Restart with the new source type if was playing
    if was_running {
        restart_after_source_switch(state, dsp_tx);
    }
}

/// Force the `rtl_tcp` status row to reset when switching
/// away from RTL-TCP. Without this, a user mid-session
/// who switches to a different source would see the
/// stale "Connected — R820T" text linger until the next
/// poll tick (which won't fire if running=false). Only
/// emits on an actual edge.
fn clear_stale_rtl_tcp_status(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    source_type: SourceType,
) {
    if source_type != SourceType::RtlTcp
        && !matches!(
            state.rtl_tcp.last_state,
            RtlTcpConnectionState::Disconnected
        )
    {
        state.rtl_tcp.last_state = RtlTcpConnectionState::Disconnected;
        let _ = dsp_tx.send(DspToUi::RtlTcpConnectionState(
            RtlTcpConnectionState::Disconnected,
        ));
    }
}

/// ACARS source-type gate for [`handle_set_source_type`] (epic
/// #474): synthesize a disengage on the live old source before
/// `cleanup()` drops the bank. Split out per the 50-NLOC gate
/// (#816 PR B).
fn auto_disable_acars_for_source_switch(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    source_type: SourceType,
) -> AcarsHandlerOutcome {
    // ACARS source-type gate (epic #474). MUST run BEFORE
    // cleanup() — cleanup() drops state.acars.bank, which
    // would make the `is_some()` check below trivially
    // false and skip the synthetic disengage entirely
    // (CR round 2 on PR #584). Running first means the
    // disengage operates on the live old source: it can
    // physically retune rate/center back to the snapshot
    // values, drop the bank, and emit the
    // AcarsEnabledChanged(Ok(false)) ack the UI is
    // waiting on. cleanup() then stops the source as
    // usual; the post-cleanup acars.bank=None becomes a
    // harmless re-set since disengage_acars
    // already cleared it.
    // Use `acars.pre_lock.is_some()` (the canonical
    // "ACARS engaged" signal), NOT `acars.bank.is_some()`.
    // The Start path intentionally invalidates the bank
    // for the lazy-rebuild window — bank can be None
    // while ACARS is still engaged. CR round 5 on PR #584.
    // While an IQ recording is open on a live source, leave the
    // disengage to `cleanup()` below: it stops the recording first
    // and then performs the forced ACARS teardown, whereas the
    // user-path disengage would be refused by the recording mutex
    // (#695) and emit a misleading failure for a switch that is
    // about to succeed.
    let defer_to_cleanup = state.recording.iq_writer.is_some() && state.running;
    // Identity-based, not capability-based: even a switch between two
    // ACARS-capable USB sources tears the lock down, because the
    // pre-lock snapshot belongs to the OLD hardware — restoring its
    // rate onto different hardware would silently clamp through the
    // new source's rate table instead of faithfully restoring the
    // user's state. Re-engaging on the new source takes one click
    // and snapshots correctly. Per review round 1 on PR #860.
    if state
        .acars
        .pre_lock
        .as_ref()
        .is_some_and(|snap| snap.source_type != source_type)
        && !defer_to_cleanup
    {
        tracing::info!(
            ?source_type,
            "ACARS auto-disabling: source type changing while engaged"
        );
        acars::disengage_acars(state, dsp_tx, activity_log::SOURCE_SWITCH)
    } else {
        AcarsHandlerOutcome::Normal
    }
}

/// Post-swap restart for [`handle_set_source_type`]: reopen the
/// source, bring the audio sink back (same status semantics as
/// [`start_audio_sink`]), and refresh the UI's capability info.
/// Split out per the 50-NLOC gate (#816 PR B).
fn restart_after_source_switch(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    log::opening(state, log::SOURCE_SWITCH);
    match open_source(state, dsp_tx) {
        Ok(()) => {
            // Clear the audio-sink offline latch on
            // a successful restart, same as the
            // other successful-start paths (engine
            // Start, SetAudioSinkType,
            // SetNetworkSinkConfig). Without this,
            // a prior-session terminal write
            // failure could leave the latch set
            // through a source-type swap and gate
            // writes off until the next explicit
            // Start command. Per `CodeRabbit`
            // round 3 on PR #351.
            // Mirror the network-specific lifecycle
            // events the other start paths emit
            // (engine Start, SetAudioSinkType,
            // SetNetworkSinkConfig). Without these,
            // a source-type swap could leave the
            // GTK network status row stuck on a
            // stale Active or Error from before the
            // swap. Per `CodeRabbit` round 5 on
            // PR #351.
            start_audio_sink(state, dsp_tx);
            state.running = true;
            send_start_epilogue(state, dsp_tx);
        }
        Err(e) => {
            log::switch_failed(state, &e);
            if !bias::lost_told(state) {
                let _ = dsp_tx.send(DspToUi::Error(format!("Source switch failed: {e}")));
            }
            let _ = dsp_tx.send(DspToUi::SourceStopped(None));
        }
    }
}
