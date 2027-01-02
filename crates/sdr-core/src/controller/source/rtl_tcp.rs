//! `rtl_tcp` client: connection-state polling, rebuild after a drop, and the
//! disconnect, retry and takeover commands.

use super::{
    DspState, DspToUi, Ended, RTL_TCP_STATE_POLL_INTERVAL, RtlTcpConnectionState, Source,
    SourceType, WefaxHandoff, handle_satellite_restore, log, mpsc, stop_source,
};

/// Poll the active source's projected `rtl_tcp_connection_state()`
/// and emit `DspToUi::RtlTcpConnectionState` on edge (state changed
/// since last emit). Throttled via `state.rtl_tcp.poll_at`.
///
/// Non-`RtlTcp` sources return `None` from the trait method — we
/// map that to `Disconnected` so the UI can track the absence
/// uniformly (source-type change → status row collapses without a
/// separate teardown signal).
pub(in crate::controller) fn poll_rtl_tcp_connection_state(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
) {
    let now = std::time::Instant::now();
    if now < state.rtl_tcp.poll_at {
        return;
    }
    state.rtl_tcp.poll_at = now + RTL_TCP_STATE_POLL_INTERVAL;

    let current = state
        .source
        .as_ref()
        .and_then(|s| s.rtl_tcp_connection_state())
        .unwrap_or(RtlTcpConnectionState::Disconnected);

    // Recheck even if a short outage began and ended within one poll.
    // Keep the manager available on a denial so the event below can
    // offer Retry or a role choice while the return tune stays pending.
    if let Some(WefaxHandoff::Reconnecting(freq)) = state.wefax.handoff
        && current.is_connected()
    {
        handle_satellite_restore(state, dsp_tx, freq);
        if !state.running {
            return;
        }
    }

    // `RtlTcpConnectionState` derives PartialEq; Retrying variants
    // with a different `retry_in` compare unequal, so the poll
    // emits twice a second during the backoff wait. That's what we
    // want — the UI renders a live countdown without the status
    // text going stale between attempt-counter bumps.
    if state.rtl_tcp.last_state != current {
        state.rtl_tcp.last_state = current.clone();
        let _ = dsp_tx.send(DspToUi::RtlTcpConnectionState(current));
    }
}

/// Destroy the current `RtlTcpSource` and construct a fresh one
/// with the latest role / `auth_key` config from `DspState`, then
/// start it. Used by both `RetryRtlTcpNow` (ordinary manual
/// retry after an `AuthRequired` / `AuthFailed` / `ControllerBusy`
/// denial) and `RetryRtlTcpWithTakeover` (the #393 "Take
/// control" one-shot).
///
/// **Why rebuild instead of stop+start the existing source:** the
/// `ClientHello` is built at `with_config(...)` time from the
/// `RtlTcpConfig` passed to the constructor. Calling `start()` on
/// the same instance replays its original hello — a newly entered
/// auth key or a flipped role would never land on the wire until
/// a full source tear-down (Stop + Play, source-type switch).
/// Rebuilding picks up the current `state.rtl_tcp.requested_role`
/// and `state.rtl_tcp.auth_key` for the next hello, which is the
/// behavior the UI expects after any denial arm.
///
/// **Sticky-command cache:** the previous source's replay
/// snapshot (gain, AGC, PPM, bias tee, direct sampling, etc.) is
/// captured via `Source::rtl_tcp_sticky_snapshot()` and restored
/// onto the new instance BEFORE `start()` so the reconnect's
/// `replay_sticky_commands` emits the same setters the old
/// session had. Without this, a takeover / auth-retry rebuild
/// would reset device state to defaults (gain = 0, AGC off, PPM
/// = 0, ...) and the user would lose their tuning setup.
///
/// `request_takeover` is the one bit of per-call config not read
/// from `DspState` — we keep takeover as an explicit one-shot
/// parameter so the next non-takeover retry or `open_source` call
/// cleanly starts without the flag.
///
/// Caller must have already ensured `state.source_type ==
/// RtlTcp` and `state.source.is_some()`. Per `CodeRabbit` round
/// 3 on PR #408.
fn rebuild_rtl_tcp_source(
    state: &mut DspState,
    dsp_tx: &std::sync::mpsc::Sender<DspToUi>,
    request_takeover: bool,
) {
    let error_prefix = if request_takeover {
        "Take control failed"
    } else {
        "Retry failed"
    };
    // Build the fresh config from the latest DspState.
    // `Default` covers timeouts + compression; role and auth
    // come from state, and `request_takeover` is the caller's
    // one-shot choice.
    let rtl_tcp_config = sdr_source_network::rtl_tcp::RtlTcpConfig {
        requested_role: state.rtl_tcp.requested_role,
        auth_key: state.rtl_tcp.auth_key.clone(),
        request_takeover,
        ..Default::default()
    };
    let mut source: Box<dyn Source> = Box::new(sdr_source_network::RtlTcpSource::with_config(
        &state.network.host,
        state.network.port,
        rtl_tcp_config,
    ));
    // Validate the new target before discarding a recoverable connection.
    if let Err(e) = reapply_rtl_tcp_rate_and_tune(state, source.as_mut(), request_takeover) {
        let _ = dsp_tx.send(DspToUi::Error(format!("{error_prefix}: {}", e.cause())));
        return;
    }
    let asked = log::ask(state);
    if let Some(mut old) = state.source.take() {
        if let Err(e) = old.stop() {
            tracing::warn!(error = %e, request_takeover, "rtl_tcp stop before rebuild failed");
        }
        // The stop has joined the client's reader, so its count is final.
        // The session and an open WAV go on with the next client.
        let now = (state.clock)();
        state.iq_loss.carry(old.iq_loss(), dsp_tx, now);
        super::scanner::log::source_stopped(state);
    }
    state.rtl_tcp.last_state = RtlTcpConnectionState::Disconnected;
    super::scanner::quiet_levels::clear(state, || super::scanner::log::Emptied::Reconnected);
    if let Err(e) = source.start() {
        tracing::warn!(
            error = %e,
            request_takeover,
            "rtl_tcp rebuild start failed"
        );
        let _ = dsp_tx.send(DspToUi::Error(format!("{error_prefix}: {}", e.cause())));
        return;
    }
    state.source = Some(source);
    log::restarted(state, asked, request_takeover);
}

/// Refresh the sample rate and hardware replay frequency before connecting.
/// A rejected tune must not replay a stale satellite or unshifted frequency.
/// Split out of [`rebuild_rtl_tcp_source`] per CR on PR #841.
fn reapply_rtl_tcp_rate_and_tune(
    state: &DspState,
    source: &mut dyn Source,
    request_takeover: bool,
) -> Result<(), sdr_types::SourceError> {
    // The snapshot stores hardware Hz. Install the offset on the empty
    // client first, then replace the cached tune with the latest RF.
    source.set_converter_offset(state.converter_offset_hz)?;
    if let Some(snapshot) = state
        .source
        .as_ref()
        .and_then(|s| s.rtl_tcp_sticky_snapshot())
    {
        source.rtl_tcp_restore_sticky_snapshot(&snapshot);
    }
    if let Err(e) = source.set_sample_rate(state.rates.configured) {
        tracing::warn!(
            error = %e,
            request_takeover,
            "rtl_tcp rebuild set_sample_rate failed"
        );
    }
    // Retry replaces the replay cache before a live restore can commit
    // center_freq. Never send the superseded satellite frequency first.
    let target = match state.wefax.handoff {
        Some(WefaxHandoff::Reconnecting(freq)) => freq,
        _ => state.center_freq,
    };
    source.tune(target)
}

/// Handler for `UiToDsp::SetRtlTcpClientConfig`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_set_rtl_tcp_client_config(
    state: &mut DspState,
    requested_role: sdr_server_rtltcp::extension::Role,
    auth_key: Option<Vec<u8>>,
) {
    // Role-only updates log the role; auth-key updates
    // log the has/not-has state, not the bytes.
    tracing::debug!(
        ?requested_role,
        auth_key_set = auth_key.is_some(),
        "set rtl_tcp client config"
    );
    state.rtl_tcp.requested_role = requested_role;
    state.rtl_tcp.auth_key = auth_key;
    // Takes effect on the NEXT connect. An already-
    // running rtl_tcp session keeps its admitted role
    // until it disconnects — changing role mid-stream
    // would require the server to re-admit the client,
    // which the wire protocol doesn't support (the
    // role byte is part of the hello). Per issue #396.
}

/// Handler for `UiToDsp::DisconnectRtlTcp`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_disconnect_rtl_tcp(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
) {
    // Only meaningful while `RtlTcp` is the active source
    // type. For any other source we log-and-drop so
    // misrouted commands from buggy UI paths don't panic.
    if state.source_type != SourceType::RtlTcp {
        tracing::debug!(
            active = ?state.source_type,
            "DisconnectRtlTcp ignored — active source is not RtlTcp"
        );
        return;
    }
    // Same teardown as every other stop path: `cleanup()`
    // stops the source AND the audio sink, finalizes WAV
    // writers, emits `NetworkSinkStatus::Inactive`, disengages
    // ACARS and flushes the imaging decoders. Dropping the
    // source by hand skipped all of that, so the next Play
    // hit `AlreadyRunning` on the sink and latched audio
    // offline for the rest of the session (#693). `cleanup()`
    // leaves `state.source = None`, so
    // `rtl_tcp_connection_state` reports Disconnected on the
    // next poll and the UI row reflects reality.
    stop_source(state, dsp_tx, Ended::DisconnectCommand);
}

/// Handler for `UiToDsp::RetryRtlTcpNow`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_retry_rtl_tcp_now(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
) {
    // "Retry now" REBUILDS the `RtlTcpSource` from the
    // latest `DspState` (role + auth_key) instead of just
    // stopping + starting the existing instance. Rebuild
    // is required because the role / auth-key config is
    // baked into `RtlTcpSource` at construction via
    // `with_config(...)`; a subsequent `start()` on the
    // same instance replays its original `ClientHello`,
    // which means a newly-entered key or flipped role
    // from the UI would never land on the wire until the
    // user forced a full source tear-down (Stop + Play,
    // source-type switch). After an `AuthRequired` /
    // `AuthFailed` / `ControllerBusy` denial those retry
    // semantics are explicitly user-driven, so the
    // rebuild is the correct behavior.
    //
    // The sticky-command replay cache (gain, AGC, PPM,
    // bias tee, direct sampling, etc.) is carried across
    // the rebuild via the Source-trait snapshot hooks so
    // the reconnect lands with the pre-retry device state.
    // Per `CodeRabbit` round 3 on PR #408.
    if state.source_type != SourceType::RtlTcp {
        tracing::debug!(
            active = ?state.source_type,
            "RetryRtlTcpNow ignored — active source is not RtlTcp"
        );
        return;
    }
    if state.source.is_none() {
        tracing::debug!("RetryRtlTcpNow ignored — no live source (was disconnected)");
        return;
    }
    rebuild_rtl_tcp_source(state, dsp_tx, /* request_takeover */ false);
}

/// Handler for `UiToDsp::RetryRtlTcpWithTakeover`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_retry_rtl_tcp_with_takeover(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
) {
    // One-shot Take-control reconnect per #396. Same
    // rebuild machinery as `RetryRtlTcpNow`, but with
    // `request_takeover = true` set on the rebuilt
    // config's `ClientHello`. The flag doesn't persist on
    // `DspState` — the next non-takeover retry or a
    // fresh `open_source` (Play after Stop, source-type
    // switch) rebuilds without it. Keeping takeover
    // "one-shot per action" matches the #393 spec:
    // takeover is an explicit user decision, not a
    // persistent preference.
    if state.source_type != SourceType::RtlTcp {
        tracing::debug!(
            active = ?state.source_type,
            "RetryRtlTcpWithTakeover ignored — active source is not RtlTcp"
        );
        return;
    }
    // Gate on a live source. After `DisconnectRtlTcp`
    // the source is gone (`state.source = None`) but
    // `state.source_type` remains `RtlTcp`, so a stale
    // "Take control" toast action could otherwise
    // recreate + start a fresh source here — breaking
    // the disconnect contract (reopen path after an
    // explicit disconnect is Play/Start, not a retry
    // command). Mirrors the `RetryRtlTcpNow` gate above.
    if state.source.is_none() {
        tracing::debug!("RetryRtlTcpWithTakeover ignored — no live source (was disconnected)");
        return;
    }
    rebuild_rtl_tcp_source(state, dsp_tx, /* request_takeover */ true);
}
