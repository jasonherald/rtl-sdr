//! Wideband decoder taps. They read the frontend output before the VFO,
//! so they see the whole span and not one channel.

use super::{
    DspState, DspToUi, ORBCOMM_STATS_INTERVAL, acars_decode_tap, activity_log, mpsc,
    orbcomm_decode_tap,
};

use crate::controller::orbcomm::moved_from;

/// Feed the ACARS channel bank and publish its channel statistics.
pub(super) fn acars(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, processed_count: usize) {
    // ACARS decode tap (#474). Runs at source rate
    // (ACARS forces frontend decim=1). Tapped BEFORE
    // the VFO so we read the full airband window
    // unchanged. Mirror of `lrpt_decode_tap`
    // but at source rate vs post-VFO 144 ksps.
    //
    // Outer guard is `acars.pre_lock.is_some()` (the
    // "ACARS engaged" signal), NOT `acars.bank.is_some()`.
    // Otherwise the lazy-init in `acars_decode_tap`
    // never runs after the Start path invalidates the
    // bank for an enable-while-stopped/startup-replay
    // path (CR round 4 on PR #584).
    if state.acars.pre_lock.is_some() {
        acars_decode_tap(
            &mut state.acars.bank,
            &mut state.acars.init_failed,
            state.sample_rate,
            state.center_freq,
            state.acars.region.channels(),
            &state.bufs.processed[..processed_count],
            dsp_tx,
            &state.acars.outputs,
        );

        // ~1 Hz channel-stats emission throttle.
        let now = std::time::Instant::now();
        let elapsed = now.duration_since(state.acars.stats_emitted_at);
        if elapsed
            >= std::time::Duration::from_millis(
                crate::acars_airband_lock::ACARS_STATS_EMIT_INTERVAL_MS,
            )
            && let Some(bank) = state.acars.bank.as_ref()
        {
            let ch_stats = bank.channels();
            // Box the slice as `Box<[ChannelStats]>` so the
            // message variant is variable-width — the
            // active region's channel count can be 6 (US-6
            // / Europe) or up to `MAX_CUSTOM_CHANNELS` for
            // a Custom region. Per Task 9 of the bundled
            // ACARS PR plan.
            let _ = dsp_tx.send(crate::messages::DspToUi::AcarsChannelStats(
                ch_stats.to_vec().into_boxed_slice(),
            ));
            state.acars.stats_emitted_at = now;
        }
    }
}

/// Feed the Orbcomm channel bank and publish its channel statistics.
pub(super) fn orbcomm(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    processed_count: usize,
) {
    // Orbcomm decode tap (#865). Like ACARS, Orbcomm
    // forces frontend decim=1 while enabled, so the
    // effective rate read here is the full source rate.
    // Unlike ACARS, it leaves the source rate and center
    // as they are. Tapped at the same
    // point as the ACARS tap (before the VFO) so it sees
    // the full instantaneous span rather than the VFO's
    // narrowed channel. The tap self-checks
    // `orbcomm.geometry` against these live values every
    // call and rebuilds on a mismatch (CR round 1), so no
    // call site outside `cleanup()` needs its own
    // invalidation clear — this covers a manual `Tune`,
    // which is accepted while Orbcomm is on. WEFAX and
    // satellite tunes are refused, and no scan retunes underneath the tap:
    // the scanner, the cluster scans and Range Search
    // exclude Orbcomm, and it excludes them.
    if state.orbcomm.enabled {
        let rate_hz = state.frontend.effective_sample_rate();
        if moved_from(state.orbcomm.geometry, rate_hz, state.center_freq).is_some() {
            activity_log::ended(state, activity_log::Part::Orbcomm, activity_log::RETUNED);
        }
        orbcomm_decode_tap(
            &mut state.orbcomm.bank,
            &mut state.orbcomm.init_failed,
            &mut state.orbcomm.geometry,
            rate_hz,
            state.center_freq,
            &state.bufs.processed[..processed_count],
            &mut state.orbcomm.events_buf,
            dsp_tx,
        );

        // ~1 Hz channel-stats emission throttle. `None`
        // means "never emitted" — treated as due so the
        // first eligible block emits immediately rather
        // than waiting a full interval.
        let now = std::time::Instant::now();
        let due = state
            .orbcomm
            .stats_emitted_at
            .is_none_or(|at| now.duration_since(at) >= ORBCOMM_STATS_INTERVAL);
        if due && let Some(bank) = state.orbcomm.bank.as_ref() {
            let ch_stats = bank.stats();
            let _ = dsp_tx.send(DspToUi::OrbcommChannelStats(ch_stats.into_boxed_slice()));
            state.orbcomm.stats_emitted_at = Some(now);
        }
    }
}
