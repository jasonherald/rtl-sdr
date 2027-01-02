//! Per-receiver settings: gain, direct sampling, device list, file looping.

use super::{
    AirspyUnit, DIRECT_SAMPLING, DIRECT_SAMPLING_MAX, DIRECT_SAMPLING_MIN, DspState, DspToUi,
    Source, SourceType, bias, change_failed, log, mpsc,
};
use sdr_types::SourceError;
use sdr_types::diag::address_host;
use tracing::Value;

/// Send a setting of the tuner to the open source, if there is one, and log
/// its answer. `setting` is the name of the value in the log, with its unit.
pub(in crate::controller) fn send(
    state: &mut DspState,
    setting: &'static str,
    requested: &dyn Value,
    write: impl FnOnce(&mut dyn Source) -> Result<(), SourceError>,
) -> Result<(), SourceError> {
    let asked = log::ask(state);
    let answer = state.source.as_mut().map(|source| write(source.as_mut()));
    let line = log::Setting {
        name: setting,
        requested,
        in_force: None,
        outcome: log::tuner_outcome(state.source_type, answer.as_ref()),
        cause: None,
    };
    log::answered(state, asked, &line);
    answer.unwrap_or(Ok(()))
}

/// Whether the value itself is not possible, so that it must not be stored
/// for the next open (#1248). With no source open nothing has refused it
/// (#551). A failed transfer says nothing about the value: the user still
/// wants it, and the UI has saved it too.
fn refused(answer: &Result<(), SourceError>) -> bool {
    matches!(answer, Err(SourceError::InvalidParameter(_)))
}

/// Handler for `UiToDsp::SetGain`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_set_gain(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    gain_db: f64,
) {
    if state.source_type == SourceType::Airspy {
        super::gain::set_legacy_step(state, dsp_tx, gain_db);
        return;
    }
    #[allow(clippy::cast_possible_truncation)]
    // Source gain is in tenths of dB (e.g., 49.6 dB = 496)
    let gain_tenths = (gain_db * 10.0) as i32;
    let answer = send(state, "gain_db", &gain_db, |source| {
        source.set_gain(gain_tenths)
    });
    if !refused(&answer) {
        state.rtl.tuner_gain_tenths_db = gain_tenths;
        // Clear the indexed-gain cache so this dB value is
        // authoritative on the next reopen. The replay
        // helper applies dB then index, so a leftover
        // `Some(index)` from a prior `SetGainByIndex`
        // dispatch would otherwise overwrite the newer dB
        // value. Per CR round 2 on PR #553.
        state.rtl.tuner_gain_index = None;
    }
    if let Err(e) = answer {
        change_failed(state, dsp_tx, "Set gain", &e);
    }
}

/// Handler for `UiToDsp::SetFileLooping`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_set_file_looping(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    looping: bool,
) {
    // Store on the state so a source rebuild (e.g. after
    // a file-path change) picks up the latest setting,
    // and also apply to the live source so an already-
    // playing file starts / stops looping at its next
    // EOF. Non-file sources silently accept per the
    // trait default. Per issue #236.
    tracing::debug!(looping, "set file looping");
    state.file.looping = looping;
    if let Some(source) = &mut state.source
        && let Err(e) = source.set_looping(looping)
    {
        tracing::warn!("set file looping failed: {e}");
        let _ = dsp_tx.send(DspToUi::Error(format!("File looping failed: {e}")));
    }
}

/// A failed scan carries no evidence that a saved selection disappeared.
/// The scan runs on a thread of its own (#1099), which sends the answer.
pub(in crate::controller) fn handle_refresh_airspy_devices(
    state: &DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
) {
    state.airspy.unit_scan.request(dsp_tx);
}

/// Handler for `UiToDsp::SetDirectSampling`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_set_direct_sampling(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    mode: i32,
) {
    if (DIRECT_SAMPLING_MIN..=DIRECT_SAMPLING_MAX).contains(&mode) {
        // Persist FIRST so a dispatch with no live source
        // survives until `open_source` runs. Per #551.
        state.rtl.direct_sampling_mode = mode;
        if let Err(e) = send(state, "direct_sampling", &mode, |source| {
            source.set_direct_sampling(mode)
        }) {
            change_failed(state, dsp_tx, DIRECT_SAMPLING, &e);
        }
    } else {
        log::impossible(state, "direct_sampling", &mode, &"no such mode");
        tracing::warn!(
            "set direct sampling rejected: mode {mode} out of range \
             ({DIRECT_SAMPLING_MIN}..={DIRECT_SAMPLING_MAX})"
        );
        let _ = dsp_tx.send(DspToUi::Error(format!(
            "Direct sampling mode {mode} out of range \
             ({DIRECT_SAMPLING_MIN}..={DIRECT_SAMPLING_MAX})"
        )));
    }
}

/// Handler for `UiToDsp::SetGainByIndex`, extracted from `handle_command`
/// (#816 PR B).
pub(in crate::controller) fn handle_set_gain_by_index(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    index: u32,
) {
    if state.source_type == SourceType::Airspy {
        super::gain::set_legacy_step(state, dsp_tx, f64::from(index));
        return;
    }
    // The bounds check depends on the live source's gain
    // table, so we can only validate when a source is
    // present — replay also bounds-checks against the
    // freshly-opened source. Per #551.
    if let Some(max) = gain_count(state)
        && (index as usize) >= max
    {
        log::impossible(state, "gain_index", &index, &"not in the gain table");
        tracing::warn!("set gain by index rejected: {index} >= {max}");
        let _ = dsp_tx.send(DspToUi::Error(format!(
            "Gain index {index} out of range (source has {max} gains)"
        )));
        return;
    }
    let answer = send(state, "gain_index", &index, |source| {
        source.set_gain_by_index(index)
    });
    if !refused(&answer) {
        state.rtl.tuner_gain_index = Some(index);
    }
    if let Err(e) = answer {
        change_failed(state, dsp_tx, "Set gain", &e);
    }
}

/// How many gains the open source has, to bounds-check an index. Two
/// sources of truth for the legal count:
///
///   1. `source.gains()` — populated for local RTL-SDR USB (the tuner's
///      discrete gain table).
///   2. The `rtl_tcp` `Connected` connection state's `gain_count` field —
///      servers publish the count but not the values, and
///      `RtlTcpSource::gains()` returns an empty slice.
///
/// Prefer (1) when it's non-empty; fall back to (2) for the `rtl_tcp`
/// case. If neither is available we dispatch the command unchecked — the
/// source may no-op (default trait impl) or surface a wire-level error
/// later. Per `CodeRabbit` round 1 on PR #360.
fn gain_count(state: &DspState) -> Option<usize> {
    let source = state.source.as_ref()?;
    let gains_len = source.gains().len();
    if gains_len > 0 {
        return Some(gains_len);
    }
    match source.rtl_tcp_connection_state() {
        Some(sdr_types::RtlTcpConnectionState::Connected { gain_count, .. }) => {
            Some(gain_count as usize)
        }
        _ => None,
    }
}

/// Handle `UiToDsp::SetNetworkConfig`.
pub(in crate::controller) fn handle_set_network_config(
    state: &mut DspState,
    hostname: String,
    port: u16,
    protocol: sdr_types::Protocol,
) {
    // A name and a password can stand before the host.
    let host = address_host(&hostname);
    tracing::debug!(hostname = %host, port, ?protocol, "set network config");
    state.network.host = hostname;
    state.network.port = port;
    state.network.protocol = protocol;
}

/// Handle `UiToDsp::SetFilePath`.
pub(in crate::controller) fn handle_set_file_path(state: &mut DspState, path: std::path::PathBuf) {
    tracing::debug!(?path, "set file path");
    state.file.path = path;
}

/// Handle `UiToDsp::SetAirspyUnit`.
pub(in crate::controller) fn handle_set_airspy_unit(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    unit: AirspyUnit,
) {
    state.airspy.unit = unit;
    if state.source_type == SourceType::Airspy {
        bias::selection_changed(state, dsp_tx);
    }
}

/// Handle `UiToDsp::SetOffsetTuning`.
pub(in crate::controller) fn handle_set_offset_tuning(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    enabled: bool,
) {
    // Persist FIRST so a dispatch with no live source
    // survives until `open_source` runs. Per #551.
    state.rtl.offset_tuning_enabled = enabled;
    if let Err(e) = send(state, "offset_tuning", &enabled, |source| {
        source.set_offset_tuning(enabled)
    }) {
        change_failed(state, dsp_tx, "Offset tuning", &e);
    }
}

/// Handle `UiToDsp::SetRtlAgc`.
pub(in crate::controller) fn handle_set_rtl_agc(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    enabled: bool,
) {
    // Persist FIRST so a dispatch with no live source
    // survives until `open_source` runs. Per #551.
    state.rtl.agc_enabled = enabled;
    if let Err(e) = send(state, "rtl_agc", &enabled, |source| {
        source.set_rtl_agc(enabled)
    }) {
        change_failed(state, dsp_tx, "RTL AGC", &e);
    }
}

/// Handle `UiToDsp::SetPpmCorrection`.
pub(in crate::controller) fn handle_set_ppm_correction(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    ppm: i32,
) {
    // Persist FIRST so a dispatch with no live source
    // survives until `open_source` runs. Per #551.
    state.rtl.ppm_correction = ppm;
    if let Err(e) = send(state, "ppm", &ppm, |source| source.set_ppm_correction(ppm)) {
        change_failed(state, dsp_tx, "PPM correction", &e);
    }
}
