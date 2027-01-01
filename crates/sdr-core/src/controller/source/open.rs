//! Open a receiver: create it, replay the persisted settings, tune and start.

use super::{
    AirspyUnit, DEVICE_INDEX, DspState, DspToUi, PriorDecimation, RtlSdrSource,
    RtlTcpConnectionState, Source, SourceType, auto_decimation_ratio, bias, mpsc, rebuild_frontend,
    rebuild_vfo_echoing, refusal,
};

/// Dispatch the persisted RTL-SDR settings that the driver programs
/// during `start()` — they have to be on the source BEFORE that call.
/// With no device open yet the source only records each value and
/// replays it at open time, so every call here is best-effort and
/// warn-logged.
///
/// - **Direct sampling**: `start()` performs the first
///   `set_center_freq`, and an HF frequency is only tunable once the
///   RTL2832 is in direct-sampling mode (the R820T can't go below
///   ~24 MHz). Dispatching it afterwards meant `start()` failed on the
///   tune and the replay was never reached.
/// - **RTL AGC, tuner gain mode, tuner gain**: `start()` programs the
///   tuner from its remembered values, falling back to first-time
///   defaults (manual, 29.7 dB) when it has none. Replaying these only
///   after `start()` forced those defaults onto the air for every Play
///   and every satellite auto-record restart — a saturated burst for a
///   0 dB + LNA chain, forced manual gain for AGC users (#703).
///
/// Order: direct sampling → RTL AGC → gain mode → gain, matching the
/// driver's own open-time programming order.
pub(in crate::controller) fn rtl_sdr_pre_start_settings(state: &DspState, source: &mut dyn Source) {
    if let Err(e) = source.set_converter_offset(state.converter_offset_hz) {
        tracing::warn!(
            error = %e,
            offset_hz = state.converter_offset_hz,
            "pre-start converter-offset dispatch failed"
        );
    }
    if let Err(e) = source.set_direct_sampling(state.rtl.direct_sampling_mode) {
        tracing::warn!(
            error = %e,
            mode = state.rtl.direct_sampling_mode,
            "pre-start direct-sampling dispatch failed"
        );
    }
    if let Err(e) = source.set_rtl_agc(state.rtl.agc_enabled) {
        tracing::warn!(
            error = %e,
            enabled = state.rtl.agc_enabled,
            "pre-start RTL AGC dispatch failed"
        );
    }
    // Gain mode before the manual value so a switch into manual mode
    // lands at the persisted gain instead of the dongle's reset default.
    if let Err(e) = source.set_gain_mode(!state.rtl.tuner_agc_auto) {
        tracing::warn!(
            error = %e,
            agc_auto = state.rtl.tuner_agc_auto,
            "pre-start tuner AGC mode dispatch failed"
        );
    }
    // librtlsdr ignores the manual gain while AGC is on, so always
    // dispatch — explicit-OFF AGC + persisted gain takes effect;
    // AGC-on + persisted gain is a harmless write.
    if let Err(e) = source.set_gain(state.rtl.tuner_gain_tenths_db) {
        tracing::warn!(
            error = %e,
            gain_tenths = state.rtl.tuner_gain_tenths_db,
            "pre-start tuner gain dispatch failed"
        );
    }
}

/// A frequency or offset was refused while the Airspy was still closed.
/// Nothing was switched, so antenna power that was on stays on.
const AIRSPY_STAYED_CLOSED: &str = "Airspy stayed closed. Bias-T unchanged.";

/// Stage the Airspy mode and step together, before antenna power or RX.
pub(in crate::controller) fn airspy_pre_start_settings(
    state: &DspState,
    source: &mut dyn Source,
) -> Result<(), String> {
    // The display tune is staged by configure_initial_tune. The unopened
    // source refuses a sum that is not a frequency here, before gain or
    // antenna power. It checks the tuner's range in `start`, still closed.
    // Keep the requested offset visible for correction on a rejected open.
    source
        .set_converter_offset(state.converter_offset_hz)
        .map_err(|e| {
            format!(
                "{AIRSPY_STAYED_CLOSED} Check frequency and Upconverter Offset. {}",
                e.cause()
            )
        })?;
    super::gain::apply(source, state.gain.airspy)
        .map_err(|e| format!("Could not set the gain: {}", e.cause()))
}

/// Re-apply the persisted RTL-SDR settings tracked on
/// [`DspState`] to a freshly-opened source. Each setting is
/// best-effort — we warn-log and toast on failure but never
/// abort the source open, since these are non-critical
/// configuration knobs and the source is otherwise streaming.
///
/// Called from [`open_source`] after `source.start()` succeeds,
/// gated on `SourceType::RtlSdr` because every replayed setting
/// is RTL-SDR-specific (no-op on Network/File/RtlTcp). The
/// source argument is `&mut dyn Source` so this runs against
/// the freshly-built `Box<dyn Source>` before it's stored on
/// `state.source`.
///
/// Apply PPM, offset tuning and the discrete gain index. Bias-T is
/// handled by [`bias::opened`] after confirming the receiver identity.
/// Direct sampling, RTL AGC, tuner gain mode
/// and gain are NOT replayed here: they are dispatched by
/// [`rtl_sdr_pre_start_settings`] ahead of `start()`, which
/// programs them itself (#703).
///
/// Per issue #551.
fn rtl_sdr_replay_persisted_settings(
    state: &DspState,
    source: &mut dyn Source,
    dsp_tx: &mpsc::Sender<DspToUi>,
) {
    if let Err(e) = source.set_ppm_correction(state.rtl.ppm_correction) {
        tracing::warn!(
            error = %e,
            ppm = state.rtl.ppm_correction,
            "re-applying persisted PPM correction on source open failed"
        );
        replay_refused(dsp_tx, "PPM correction", &e);
    }

    // Only replay an *enabled* offset-tuning state. The
    // librtlsdr R820T-family branch returns `InvalidParameter`
    // for every `set_offset_tuning` call regardless of the
    // value — even setting it to `false`, which is already the
    // driver default. Replaying `false` on every source open
    // therefore generated a spurious "Offset tuning failed"
    // toast for the vast majority of users (R820T2 / R828D
    // dongles) at every Play / source-type switch / source-
    // restart, even when they never enabled the toggle.
    // Replaying `true` still goes through — that's the actual
    // hardware-state restore path that matters for E4000
    // tuners. The user-driven toggle (the `SetOffsetTuning`
    // handler at line ~1693) keeps surfacing errors so an
    // explicit user action gets explicit feedback. Per issue
    // #564.
    if state.rtl.offset_tuning_enabled
        && let Err(e) = source.set_offset_tuning(true)
    {
        tracing::warn!(
            error = %e,
            "re-applying persisted offset-tuning on source open failed"
        );
        replay_refused(dsp_tx, "Offset tuning", &e);
    }

    // Discrete gain index — only when the FFI/scanner side has
    // explicitly chosen one. Bounds-check against the freshly-
    // opened source's gain table: the index can be stale (set
    // via FFI before any source was open, or persisted from a
    // prior session against a different dongle), and replaying
    // it unchecked produces a recurring startup toast on every
    // open until the user overwrites it. Mirrors the live
    // `UiToDsp::SetGainByIndex` handler's pre-check. Skip when
    // `gains().len() == 0` — the rtl_tcp path can't populate it
    // synchronously, but the replay helper is gated to
    // `SourceType::RtlSdr` upstream, where the local USB driver
    // does fill the table at open time. Per CR round 1 on
    // PR #553.
    replay_tuner_gain_index(state, source, dsp_tx);
}

/// Replay a persisted discrete tuner-gain index, bounds-checked
/// against the freshly-opened source's gain table — the index can be
/// stale (persisted from a prior session against a different dongle),
/// and replaying it unchecked produces a recurring startup toast on
/// every open. Mirrors the live `UiToDsp::SetGainByIndex` handler's
/// pre-check; skips when the table is empty (`rtl_tcp` can't populate
/// it synchronously). Per CR round 1 on PR #553; split out of
/// [`rtl_sdr_replay_persisted_settings`] per CR on PR #841.
fn replay_tuner_gain_index(
    state: &DspState,
    source: &mut dyn Source,
    dsp_tx: &mpsc::Sender<DspToUi>,
) {
    if let Some(index) = state.rtl.tuner_gain_index {
        let gains_len = source.gains().len();
        if gains_len > 0 && (index as usize) >= gains_len {
            tracing::warn!(
                index,
                gains_len,
                "re-applying persisted tuner gain index rejected: out of range"
            );
            let _ = dsp_tx.send(DspToUi::Error(format!(
                "Gain index {index} out of range (source has {gains_len} gains)"
            )));
        } else if let Err(e) = source.set_gain_by_index(index) {
            tracing::warn!(
                error = %e,
                index,
                "re-applying persisted tuner gain index on source open failed"
            );
            replay_refused(dsp_tx, "Set gain", &e);
        }
    }
}

/// Tell the user of a saved setting that the receiver did not take. The
/// bias-T request that follows the replay finds a lost connection too, and
/// reports it under the name of the opened receiver.
fn replay_refused(dsp_tx: &mpsc::Sender<DspToUi>, what: &str, error: &sdr_types::SourceError) {
    if !matches!(error, sdr_types::SourceError::Disconnected { .. }) {
        let _ = dsp_tx.send(DspToUi::Error(refusal(what, error)));
    }
}

/// Construct the right [`Source`] implementation for the current
/// `state.source_type`, applying construction-time config (file
/// looping, `rtl_tcp` role/auth). Pure factory — rate/tune/start and
/// the persisted-settings replay stay in [`open_source`]. Split out
/// per CR on PR #841.
fn create_source_instance(state: &DspState) -> Box<dyn Source> {
    #[cfg(test)]
    if let Some(factory) = state.source_factory {
        return factory(state.source_type);
    }
    match state.source_type {
        SourceType::RtlSdr => Box::new(RtlSdrSource::new(DEVICE_INDEX)),
        // An invalid saved selection is rejected by prepare_airspy
        // before start() can claim the first available receiver.
        SourceType::Airspy => {
            let mut source = sdr_source_airspy::AirspySource::new();
            if let AirspyUnit::Serial(serial) = state.airspy.unit {
                source.set_device_serial(Some(serial));
            }
            Box::new(source)
        }
        SourceType::Network => Box::new(sdr_source_network::NetworkSource::new(
            &state.network.host,
            state.network.port,
            state.network.protocol,
        )),
        SourceType::File => {
            // Apply the persisted loop flag to the freshly-
            // constructed source so a replay after a path
            // change honors the latest setting — without
            // this, switching files would reset looping to
            // the constructor default. Per issue #236.
            let mut fs = sdr_source_file::FileSource::new(&state.file.path);
            fs.set_looping(state.file.looping);
            Box::new(fs)
        }
        // rtl_tcp client: connects to a remote `rtl_tcp`-compatible
        // server, handshakes the 12-byte RTL0 header, and routes
        // future tune / gain / PPM messages through the 5-byte
        // command channel. Reuses the `network.host` + `network.port`
        // config fields for address, but also threads the #396
        // `requested_role` + `auth_key` fields from state into an
        // `RtlTcpConfig` so the hello carries the user's choices.
        //
        // **Capability signals, in narrow scope:**
        // - `codecs=3` in the mDNS TXT record says "this server
        //   parses `ClientHello`, so a hello won't be mis-framed as
        //   two 5-byte commands." That makes `compression`,
        //   `request_takeover`, and `requested_role` opt-ins wire-
        //   safe on this server. It does **NOT** prove the server
        //   supports auth — auth uses the v2 protocol path, which
        //   `codecs=3` doesn't speak to.
        // - Auth capability is a separate signal: the #394 servers
        //   advertise `auth_required` (present in the mDNS TXT
        //   record and persisted on `FavoriteEntry`) AND accept
        //   hellos with `PROTOCOL_VERSION_V2`. Eager-auth hellos
        //   therefore require v2 — `required_protocol_version(flags)`
        //   in `sdr-source-network` picks the minimum viable version
        //   from the flag set, returning v2 when `FLAG_HAS_AUTH` is
        //   set. Sending an auth-bearing hello to a `codecs=3`-only
        //   server that doesn't understand v2 will bounce at the
        //   server's version gate.
        //
        // The source panel's discovery gating is responsible for
        // refusing role / compression / takeover opt-ins against
        // legacy-only (non-`codecs=3`) servers, and for only
        // offering the auth field on servers that advertise
        // `auth_required`. Per #396 / `CodeRabbit` round 2 on
        // PR #408.
        SourceType::RtlTcp => {
            let rtl_tcp_config = sdr_source_network::rtl_tcp::RtlTcpConfig {
                requested_role: state.rtl_tcp.requested_role,
                auth_key: state.rtl_tcp.auth_key.clone(),
                ..Default::default()
            };
            Box::new(sdr_source_network::RtlTcpSource::with_config(
                &state.network.host,
                state.network.port,
                rtl_tcp_config,
            ))
        }
    }
}

/// Set the initial sample rate and display frequency before opening a device.
fn configure_initial_tune(state: &DspState, source: &mut dyn Source) -> Result<(), String> {
    // First available can resolve to a different board on the next Play.
    // Map the saved request afresh, even if the previous open clamped it.
    let requested = if state.source_type == SourceType::Airspy && state.acars.pre_lock.is_none() {
        state.rates.airspy_hz.unwrap_or(state.rates.configured)
    } else {
        state.rates.configured
    };
    if let Err(e) = source.set_sample_rate(requested) {
        if state.source_type == SourceType::File {
            tracing::warn!("file source sample rate mismatch: {e}");
        } else {
            return Err(e.cause());
        }
    }

    // The remote client queues hardware Hz for the first handshake.
    if state.source_type == SourceType::RtlTcp {
        source
            .set_converter_offset(state.converter_offset_hz)
            .map_err(|e| e.cause())?;
    }
    // Raw IQ streams and recordings have no tunable hardware.
    if matches!(
        state.source_type,
        SourceType::RtlSdr | SourceType::RtlTcp | SourceType::Airspy
    ) {
        source.tune(state.center_freq).map_err(|e| e.cause())?;
    }
    Ok(())
}

pub(in crate::controller) fn start_configured_source(
    state: &mut DspState,
    source: &mut dyn Source,
    dsp_tx: &mpsc::Sender<DspToUi>,
) -> Result<(), String> {
    // Settings the driver programs during `start()` must reach the
    // source BEFORE it, not in the post-start replay below — see
    // `rtl_sdr_pre_start_settings` for why each one is there.
    if state.source_type == SourceType::RtlSdr {
        rtl_sdr_pre_start_settings(state, source);
    }
    if state.source_type == SourceType::Airspy {
        airspy_pre_start_settings(state, source)?;
        bias::prepare_airspy(state, source)?;
    }

    match source.start() {
        Ok(()) => {}
        Err(sdr_types::SourceError::StartCleanupFailed { start, cleanup }) => {
            let receiver = bias::receiver_label(state);
            state
                .bias
                .report_release_failure(dsp_tx, &receiver, &cleanup);
            return Err(start);
        }
        Err(error @ sdr_types::SourceError::Disconnected { .. }) => {
            let lost = bias::Lost::in_start(state);
            state.bias.report_lost(dsp_tx, lost);
            return Err(error.cause());
        }
        // The Airspy checks the tuner's range before it opens the receiver.
        Err(error @ sdr_types::SourceError::OutOfTunerRange(_))
            if state.source_type == SourceType::Airspy =>
        {
            return Err(format!("{AIRSPY_STAYED_CLOSED} {error}"));
        }
        Err(error) => return Err(error.cause()),
    }

    // Replay the remaining tuner settings after the device is running.
    if state.source_type == SourceType::RtlSdr {
        rtl_sdr_replay_persisted_settings(state, source, dsp_tx);
    }
    Ok(())
}

/// Open the active IQ source and configure it for streaming. The caller
/// says that the start failed and shows the error, which is only the cause
/// ([`sdr_types::SourceError::cause`]), unless [`bias::lost_told`] says
/// that a lost connection has been reported in its place.
pub(in crate::controller) fn open_source(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
) -> Result<(), String> {
    bias::opening(state);
    super::scanner::quiet_levels::clear(state, || super::scanner::log::Emptied::SourceOpened);
    let mut source: Box<dyn Source> = create_source_instance(state);

    configure_initial_tune(state, source.as_mut())?;
    start_configured_source(state, source.as_mut(), dsp_tx)?;

    // Sync sample rate from the source (file sources have fixed rates).
    state.sample_rate = source.sample_rate();

    // Auto-adjust decimation for the source's actual sample rate. An
    // Orbcomm lock armed before Play holds the ratio at 1, because its
    // decoder needs the whole span (#901). ACARS takes the ratio back
    // after the start.
    let if_rate = state.radio.demod_config().if_sample_rate;
    let auto_decim = auto_decimation_ratio(state.sample_rate, if_rate);
    if state.orbcomm.pre_decim.is_none() && auto_decim != state.frontend.decim_ratio() {
        tracing::info!(auto_decim, "auto-adjusting decimation for source rate");
        let _ = state.frontend.set_decimation(auto_decim);
    }

    // Rebuild frontend and VFO before committing the source to state.
    // If either fails, stop the source to avoid a leaked running source.
    if let Err(e) = rebuild_frontend(state).and_then(|()| rebuild_vfo_echoing(state, dsp_tx)) {
        let receiver = bias::receiver_label(state);
        let lost = bias::Lost::after_start(state);
        bias::stop(&mut state.bias, source.as_mut(), dsp_tx, &receiver, lost);
        return Err(e);
    }
    // The open can no longer fail, so the choice made above is now what an
    // Orbcomm lock's release gives back (#1219).
    if let Some(prior) = state.orbcomm.pre_decim.as_mut() {
        *prior = PriorDecimation {
            ratio: auto_decim,
            of_rate_hz: state.sample_rate,
        };
    }
    // A fresh open can clamp the preference to this unit's table.
    // A decoder lock's snapshot needs the rate the unit runs at.
    if state.source_type == SourceType::Airspy {
        state.rates.configured = state.sample_rate;
        state.gain.reopen_required = false;
    }
    state.iq_loss.open(state.source_id, dsp_tx, (state.clock)());
    if state.source_type == SourceType::RtlTcp {
        state.rtl_tcp.last_state = RtlTcpConnectionState::Disconnected;
        state.rtl_tcp.poll_at = std::time::Instant::now();
    }
    state.source = Some(source);
    bias::opened(state, dsp_tx);

    tracing::info!(
        sample_rate = state.sample_rate,
        center_freq = state.center_freq,
        "source opened"
    );
    Ok(())
}
