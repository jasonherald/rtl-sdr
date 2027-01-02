//! Audio/IQ recording helpers shared by the command handlers.

use super::activity_log::Part;
use super::{
    AUDIO_CHANNELS, AUDIO_SAMPLE_RATE, AudioSinkSlot, AudioSinkType, DspState, DspToUi,
    IQ_CHANNELS, NetworkSinkStatus, ScannerMutexReason, WavWriter, activity_log, iq_loss, mpsc,
    refused, transcription,
};
use crate::sink_slot::{
    DEFAULT_NETWORK_SINK_HOST, DEFAULT_NETWORK_SINK_PORT, DEFAULT_NETWORK_SINK_PROTOCOL,
};
use sdr_types::{Protocol, SinkError};

/// Where the audio goes: the sink in use, and the settings of both kinds of sink.
pub(super) struct Sink {
    pub(super) slot: AudioSinkSlot,
    /// Which sink variant is currently active. Mirror of
    /// `sink.slot.kind()` kept on the state so handlers can
    /// branch on type without matching the enum every time. Per
    /// issue #247.
    pub(super) kind: AudioSinkType,
    /// Last user-picked local audio device UID (`PipeWire` node
    /// name on Linux, `AudioDevice` UID on macOS). Empty string =
    /// system default. Persisted across sink-type swaps so a
    /// Network → Local switch reapplies the user's prior device
    /// pick instead of falling back to default.
    pub(super) device_uid: String,
    /// Network sink hostname. Defaults to `localhost` to match
    /// the GTK source-network panel's defaults so switching to
    /// the network sink without an explicit configure step still
    /// produces a usable bind.
    pub(super) network_host: String,
    /// Network sink port. Defaults to `1234` matching the
    /// existing IQ source-network port default.
    pub(super) network_port: u16,
    /// Network sink protocol. Defaults to TCP server.
    pub(super) network_protocol: sdr_types::Protocol,
    /// Latched after a terminal `write_samples` failure
    /// (`SinkError::Disconnected` / `NotRunning`) so the next
    /// audio block doesn't re-fire the same warning + status
    /// event. Cleared on every successful `sink.slot.start()`
    /// — which means a sink-type swap, a network reconfig
    /// rebuild, or a fresh engine `Start` all rearm the path.
    /// Per `CodeRabbit` round 2 on PR #351.
    pub(super) offline: bool,
}

impl Sink {
    /// The state of a new engine.
    pub(super) fn new() -> Self {
        Self {
            slot: AudioSinkSlot::local_default(),
            kind: AudioSinkType::Local,
            device_uid: String::new(),
            network_host: DEFAULT_NETWORK_SINK_HOST.to_string(),
            network_port: DEFAULT_NETWORK_SINK_PORT,
            network_protocol: DEFAULT_NETWORK_SINK_PROTOCOL,
            offline: false,
        }
    }
}

/// The WAV writers of the audio and IQ recordings that are running.
pub(super) struct Recording {
    pub(super) audio_writer: Option<WavWriter>,
    pub(super) iq_writer: Option<WavWriter>,
}

impl Recording {
    /// The state of a new engine.
    pub(super) fn new() -> Self {
        Self {
            audio_writer: None,
            iq_writer: None,
        }
    }
}

/// The generic audio tap: its channel and its decimation phase.
pub(super) struct Tap {
    /// Generic audio tap — when Some, post-demod audio is downsampled
    /// to 16 kHz mono f32 and dropped into this channel. Distinct
    /// from `transcription.tx` so embedders can receive
    /// recognizer-ready samples without pulling in the
    /// sdr-transcription dependency.
    pub(super) tx: Option<std::sync::mpsc::SyncSender<Vec<f32>>>,
    /// Decimation phase carried across `stereo_48k_to_mono_16k`
    /// calls on the audio tap path. Without it, successive DSP
    /// blocks whose lengths aren't multiples of 3 would produce
    /// duplicate / dropped samples at block boundaries. Reset on
    /// `EnableAudioTap` so a fresh session starts at phase 0. Per
    /// `CodeRabbit` round 1 on PR #349.
    pub(super) phase: usize,
    /// Chunks that the consumer took since the app started, and those for
    /// which its queue had no room. For the log.
    pub(super) blocks_sent: u64,
    pub(super) blocks_dropped: u64,
}

impl Tap {
    /// The state of a new engine.
    pub(super) fn new() -> Self {
        Self {
            tx: None,
            phase: 0,
            blocks_sent: 0,
            blocks_dropped: 0,
        }
    }
}

/// Is audio or IQ recording currently active?
pub(super) fn recording_active(state: &DspState) -> bool {
    state.recording.audio_writer.is_some() || state.recording.iq_writer.is_some()
}

/// Stop any active recording. Returns `true` if anything was
/// actually stopped (caller emits a mutex-stopped event only in
/// that case, avoiding spurious toasts when scanner enables
/// with nothing to stop).
pub(super) fn stop_any_recording(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) -> bool {
    let mut stopped = false;
    if state.recording.audio_writer.take().is_some() {
        let _ = dsp_tx.send(DspToUi::AudioRecordingStopped);
        stopped = true;
    }
    super::iq_loss::stop_recording(state, dsp_tx, None) || stopped
}

/// User-facing message for a failed recording write. The WAV size cap
/// (#694) is an expected end-of-file condition, not a fault, so it gets
/// its own wording.
pub(super) fn recording_write_error_message(kind: &str, err: &std::io::Error) -> String {
    // A full filesystem also arrives as `StorageFull`; only the writer's
    // typed marker means the WAV structural limit.
    if crate::wav_writer::is_wav_limit(err) {
        format!("{kind} recording stopped: WAV 4 GiB limit reached")
    } else {
        format!("{kind} recording write failed")
    }
}

/// Returns `true` (after warn-logging and toasting) when an IQ
/// recording is open. The WAV header committed to the sample rate at
/// start, so a rate change mid-recording would silently desync header
/// and data (#695). Mirrors [`acars_lock_rejects_geometry_change`].
pub(super) fn iq_recording_rejects_rate_change(
    state: &DspState,
    dsp_tx: &mpsc::Sender<crate::messages::DspToUi>,
    cmd_label: &str,
) -> bool {
    if state.recording.iq_writer.is_some() {
        refused::warn(cmd_label, refused::IQ_RECORDING);
        let _ = dsp_tx.send(crate::messages::DspToUi::Error(format!(
            "{cmd_label} ignored: an IQ recording is in progress. \
             Stop the recording to change the sample rate."
        )));
        return true;
    }
    false
}

/// Mono-downmix the radio's pre-gate audio into `buf` by averaging
/// L+R — equivalent to taking either channel for FM-demodulated
/// audio once any stereo pilot is filtered out. Pre-gate audio
/// because the speaker path zeroes on a closed power / CTCSS /
/// voice squelch, and the imaging subcarriers have no speech
/// cadence, so the gated buffer would feed the decoders black
/// lines on every fade (#734). Shared by the APT and SSTV taps
/// per CR on PR #841.
pub(super) fn downmix_pre_gate_mono(
    radio: &sdr_radio::RadioModule,
    audio_count: usize,
    buf: &mut Vec<f32>,
) {
    // `extend` over a `map` iterator is exact-size, so `Vec`'s
    // internal reserve is precise — no manual `reserve` needed.
    buf.clear();
    buf.extend(
        radio.pre_gate_audio()[..audio_count]
            .iter()
            .map(|s| f32::midpoint(s.l, s.r)),
    );
}

/// Handler for `UiToDsp::SetAudioSinkType`, extracted from `handle_command`
/// (#816 PR B).
pub(super) fn handle_set_audio_sink_type(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    new_type: AudioSinkType,
) {
    tracing::info!(?new_type, "set audio sink type");
    if state.sink.kind == new_type {
        return;
    }
    // Snapshot the previous type so the post-swap
    // status logic can emit the correct "transitioning
    // away from network" event even when the
    // replacement local sink fails to start. Per
    // CodeRabbit round 2 on PR #351.
    let prev_type = state.sink.kind;
    activity_log::ended(state, Part::Audio, activity_log::SINK_CHANGED);
    // Stop the current sink so it releases its underlying
    // resource (audio device handle / socket) before we
    // construct the replacement.
    if let Err(e) = state.sink.slot.stop() {
        tracing::warn!("audio sink stop during type swap failed: {e}");
    }
    // Build the new sink.
    state.sink.slot = match new_type {
        AudioSinkType::Local => AudioSinkSlot::local_default(),
        AudioSinkType::Network => AudioSinkSlot::network(
            &state.sink.network_host,
            state.sink.network_port,
            state.sink.network_protocol,
        ),
    };
    state.sink.kind = new_type;
    // Re-apply the persisted local-device pick so the
    // post-swap Local sink routes to the user's last
    // choice instead of the system default. No-op for
    // Network.
    if matches!(new_type, AudioSinkType::Local)
        && let Err(e) = state.sink.slot.set_target(&state.sink.device_uid)
    {
        tracing::warn!("post-swap set_target failed: {e}");
    }
    start_swapped_sink(state, dsp_tx, new_type, prev_type);
}
/// Lifecycle half of [`handle_set_audio_sink_type`]: bring the
/// replacement sink online when the engine is running and emit the
/// real start/stop status transitions (per `CodeRabbit` rounds 1/2/6
/// on PR #351). Split out per the 50-NLOC gate (#816 PR B).
fn start_swapped_sink(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    new_type: AudioSinkType,
    prev_type: AudioSinkType,
) {
    // Bring the new sink online if the engine is already
    // running. Otherwise it'll start on the next Start
    // command — and we emit `Inactive` rather than
    // `Active` because the sink isn't really on the wire
    // yet. Per CodeRabbit round 1 on PR #351, status
    // events must reflect REAL lifecycle, not just the
    // user's selected type.
    if state.running {
        match state.sink.slot.start() {
            Ok(()) => {
                // Successful start clears the offline
                // latch so the audio write path resumes.
                state.sink.offline = false;
                if matches!(new_type, AudioSinkType::Network) {
                    let _ = dsp_tx.send(DspToUi::NetworkSinkStatus(NetworkSinkStatus::Active {
                        endpoint: format!(
                            "{}:{}",
                            state.sink.network_host, state.sink.network_port
                        ),
                        protocol: state.sink.network_protocol,
                    }));
                } else {
                    // Switched away from network → that
                    // sink is no longer streaming. Emit
                    // Inactive so the panel's status row
                    // clears.
                    let _ = dsp_tx.send(DspToUi::NetworkSinkStatus(NetworkSinkStatus::Inactive));
                }
            }
            Err(e) => {
                // Latch so the next DSP block doesn't re-fire
                // the same terminal error against a stopped
                // sink. Per CodeRabbit round 6 on PR #351.
                state.sink.offline = true;
                tracing::warn!("audio sink start after type swap failed: {e}");
                if matches!(new_type, AudioSinkType::Network) {
                    let _ = dsp_tx.send(DspToUi::NetworkSinkStatus(NetworkSinkStatus::Error {
                        message: format!("{e}"),
                    }));
                } else {
                    let _ = dsp_tx.send(DspToUi::Error(format!("Audio sink failed to start: {e}")));
                    // Even on failure, the network sink
                    // is gone — emit Inactive so the
                    // panel's status row clears its
                    // "Active" state. Per CodeRabbit
                    // round 2 on PR #351.
                    if matches!(prev_type, AudioSinkType::Network) {
                        let _ =
                            dsp_tx.send(DspToUi::NetworkSinkStatus(NetworkSinkStatus::Inactive));
                    }
                }
            }
        }
    } else {
        // Engine not running — nothing is on the wire.
        // Always emit Inactive so the panel doesn't
        // misreport a not-yet-bound sink as Active. The
        // matching Active will fire from the Start
        // handler if/when the user starts the engine.
        let _ = dsp_tx.send(DspToUi::NetworkSinkStatus(NetworkSinkStatus::Inactive));
    }
}

/// Handler for `UiToDsp::SetNetworkSinkConfig`, extracted from `handle_command`
/// (#816 PR B).
pub(super) fn handle_set_network_sink_config(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    hostname: &str,
    port: u16,
    protocol: Protocol,
) {
    let host = sdr_types::diag::address_host(hostname);
    tracing::info!(hostname = %host, port, ?protocol, "set network sink config");
    // Persist on state so a future SetAudioSinkType swap
    // picks the new values up.
    hostname.clone_into(&mut state.sink.network_host);
    state.sink.network_port = port;
    state.sink.network_protocol = protocol;
    // If the network sink is currently selected, rebuild
    // it inline so the new endpoint takes effect now.
    // Status events fire only on the real start
    // outcome (Active on success, Error on failure,
    // Inactive when the engine isn't running yet) — per
    // CodeRabbit round 1 on PR #351.
    if matches!(state.sink.kind, AudioSinkType::Network) {
        activity_log::ended(state, Part::Audio, activity_log::SINK_CHANGED);
        if let Err(e) = state.sink.slot.stop() {
            tracing::warn!("network sink stop during reconfig failed: {e}");
        }
        state.sink.slot = AudioSinkSlot::network(hostname, port, protocol);
        if state.running {
            match state.sink.slot.start() {
                Ok(()) => {
                    state.sink.offline = false;
                    let _ = dsp_tx.send(DspToUi::NetworkSinkStatus(NetworkSinkStatus::Active {
                        endpoint: format!("{hostname}:{port}"),
                        protocol,
                    }));
                }
                Err(e) => {
                    // Latch — per CodeRabbit round 6 on PR #351.
                    state.sink.offline = true;
                    tracing::warn!("network sink restart after reconfig failed: {e}");
                    let _ = dsp_tx.send(DspToUi::NetworkSinkStatus(NetworkSinkStatus::Error {
                        message: format!("{e}"),
                    }));
                }
            }
        } else {
            // Engine not running — sink rebuilt but not
            // bound. Status stays Inactive.
            let _ = dsp_tx.send(DspToUi::NetworkSinkStatus(NetworkSinkStatus::Inactive));
        }
    }
}

/// Handler for `UiToDsp::StartAudioRecording`, extracted from `handle_command`
/// (#816 PR B).
pub(super) fn handle_start_audio_recording(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    path: std::path::PathBuf,
) {
    tracing::info!(?path, "start audio recording");
    // Open the writer FIRST. If it fails we want to leave
    // the scanner untouched — sending `ScannerMutexStopped`
    // before knowing the recording actually started would
    // visibly kill the scanner in the UI and misleadingly
    // tell the user recording started.
    match recording_writer(state, dsp_tx, &path, AUDIO_SAMPLE_RATE, AUDIO_CHANNELS) {
        Ok(None) => {}
        Ok(Some(writer)) => {
            // Recording ↔ transcription leg: stop any active
            // transcription tap so the two don't run concurrently.
            // `stop_transcription` is silent (no DspToUi event) —
            // the transcription lifecycle has no feedback channel
            // today, matching the existing DisableTranscription
            // path. UI-switch resync is a known follow-up.
            transcription::cut(state, activity_log::RECORDING);
            state.recording.audio_writer = Some(writer);
            let _ = dsp_tx.send(DspToUi::AudioRecordingStarted(path));
        }
        Err(e) => {
            tracing::warn!("failed to start audio recording: {e}");
            let _ = dsp_tx.send(DspToUi::Error(format!("Audio record failed: {e}")));
        }
    }
}

/// Handler for `UiToDsp::StartIqRecording`, extracted from `handle_command`
/// (#816 PR B).
pub(super) fn handle_start_iq_recording(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    path: std::path::PathBuf,
) {
    tracing::info!(?path, "start IQ recording");
    // The header bakes in `state.sample_rate`, which is only
    // authoritative while a source is open (it is read back
    // from the hardware in `open_source`). With no source
    // there is no IQ to record anyway, and a writer opened
    // now would get whatever stale rate the last session
    // left behind (#695).
    if state.source.is_none() {
        refused::warn("StartIqRecording", refused::NOT_RUNNING);
        let _ = dsp_tx.send(DspToUi::Error(
            "IQ record failed: press Play before recording IQ".to_string(),
        ));
        return;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let iq_rate = state.sample_rate as u32;
    // Open-first, apply-mutex-on-success — same rationale
    // as `StartAudioRecording` above.
    match recording_writer(state, dsp_tx, &path, iq_rate, IQ_CHANNELS) {
        Ok(None) => {}
        Ok(Some(writer)) => {
            // Recording ↔ transcription mutex — see
            // StartAudioRecording for rationale.
            transcription::cut(state, activity_log::RECORDING);
            super::iq_loss::stop_recording(state, dsp_tx, None);
            // This start marker only bounds a final overrun. The first
            // successful write establishes the baseline for gaps in the WAV.
            state
                .iq_loss
                .begin(state.source.as_ref().and_then(|source| source.iq_loss()));
            state.recording.iq_writer = Some(writer);
            let _ = dsp_tx.send(DspToUi::IqRecordingStarted(path));
        }
        Err(e) => {
            tracing::warn!("failed to start IQ recording: {e}");
            let _ = dsp_tx.send(DspToUi::Error(format!("IQ record failed: {e}")));
        }
    }
}

/// Handler for `UiToDsp::EnableAudioTap`, extracted from `handle_command`
/// (#816 PR B).
pub(super) fn handle_enable_audio_tap(
    state: &mut DspState,
    tx: std::sync::mpsc::SyncSender<Vec<f32>>,
) {
    // Generic audio tap — post-demod, pre-volume, resampled to
    // 16 kHz mono and dropped into `tx`. Distinct from the
    // transcription tap above so embedders receive
    // recognizer-ready samples without pulling in the
    // sdr-transcription dep.
    state.audio_tap.tx = Some(tx);
    // Reset the decimation phase so a new tap session starts
    // at clean 3:1 alignment — otherwise a stale phase from
    // a previous session (disabled, then re-enabled) would
    // desynchronize the 16 kHz timebase until the phase
    // wraps.
    state.audio_tap.phase = 0;
    tracing::info!("audio tap enabled");
}

/// Only an away visit needs a fallible return tune. Preserve open-first
/// behavior elsewhere, including for an active sequential scanner.
fn recording_writer(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    path: &std::path::Path,
    rate: u32,
    channels: u16,
) -> std::io::Result<Option<WavWriter>> {
    let scanning = state.scanner_active();
    let writer = if super::cluster::on_manual_center(state) {
        let writer = WavWriter::new(path, rate, channels)?;
        super::cluster::retire(state, dsp_tx, super::scanner::log::RECORDING);
        writer
    } else {
        let Some(writer) = WavWriter::after_handoff(path, rate, channels, || {
            super::cluster::stop(state, dsp_tx, super::scanner::log::RECORDING).is_ok()
        })?
        else {
            return Ok(None);
        };
        writer
    };
    if scanning {
        super::scanner::stop_scan(state, dsp_tx, super::scanner::log::RECORDING);
        let _ = dsp_tx.send(DspToUi::ScannerMutexStopped(
            ScannerMutexReason::ScannerStoppedForRecording,
        ));
    }
    Ok(Some(writer))
}

/// Handler for `UiToDsp::DisableAudioTap`, delegated from
/// `handle_command` (CR on PR #842).
pub(super) fn handle_disable_audio_tap(state: &mut DspState) {
    state.audio_tap.tx = None;
    tracing::info!("audio tap disabled");
}

/// Both receive paths deliver their final stereo PCM through this sink.
pub(super) fn play(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, audio_count: usize) {
    // Apply volume with perceptual (power-law) scaling.
    // Quadratic curve maps the linear slider to perceived loudness.
    let vol = state.volume * state.volume;
    for s in &mut state.bufs.audio[..audio_count] {
        s.l *= vol;
        s.r *= vol;
    }

    // Scanner mute: fill the audio buffer with
    // silence in-place when the scanner is in a
    // non-Listening phase (Retuning / Dwelling /
    // Hanging). The DSP chain still runs — we only
    // silence the PCM that reaches the audio device.
    // No allocation per block; `slice.fill` overwrites
    // existing contents.
    if state.scan.muted {
        state.bufs.audio[..audio_count].fill(sdr_types::Stereo::default());
    }

    // Send to the selected audio sink.
    if audio_count > 0 {
        state.diag.audio_frames_written = state
            .diag
            .audio_frames_written
            .saturating_add(audio_count as u64);
    }
    // Skip the write if the sink has already
    // gone offline this session. Without this
    // gate, every audio block would re-trip
    // the terminal-error branch below (the
    // sink stays in place after stop(), so
    // `write_samples` keeps returning
    // NotRunning) and re-emit the same
    // status/error event at DSP cadence —
    // ~50 events/sec of log noise + UI churn.
    // Per `CodeRabbit` round 2 on PR #351.
    // Cleared on the next successful start.
    if !state.sink.offline
        && let Err(e) = state
            .sink
            .slot
            .write_samples(&state.bufs.audio[..audio_count])
    {
        handle_sink_error(state, dsp_tx, &e);
    }
}

pub(super) fn handle_sink_error(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    e: &SinkError,
) {
    // Terminal failures: surface to UI once and stop the sink.
    if matches!(e, SinkError::Disconnected | SinkError::NotRunning) {
        tracing::warn!(
            sink_type = ?state.sink.kind,
            "audio sink died: {e}"
        );
        // Distinct event for the network sink so the
        // settings panel's status row can update
        // independently of the toast for local
        // device failures. Per issue #247.
        if matches!(state.sink.kind, AudioSinkType::Network) {
            let _ = dsp_tx.send(DspToUi::NetworkSinkStatus(NetworkSinkStatus::Error {
                message: format!("{e}"),
            }));
        } else {
            let _ = dsp_tx.send(DspToUi::Error(
                "Audio output lost — restart playback".to_string(),
            ));
        }
        activity_log::ended(state, Part::Audio, activity_log::SINK_FAILED);
        let _ = state.sink.slot.stop();
        // Latch — see the docstring on
        // `sink.offline` for the
        // full one-shot rationale.
        state.sink.offline = true;
    } else {
        activity_log::write_failed(state, e);
    }
}

/// Handle `UiToDsp::SetVolume`.
pub(super) fn handle_set_volume(state: &mut DspState, vol: f32) {
    tracing::debug!(volume = vol, "set volume");
    state.volume = vol;
}

/// Handle `UiToDsp::SetAudioDevice`.
pub(super) fn handle_set_audio_device(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    node_name: &str,
) {
    tracing::info!(target_node = %node_name, "set audio device");
    // Persist the UID so a future Network → Local
    // sink-type swap can re-apply the user's pick
    // instead of falling back to the system default.
    // Per issue #247.
    node_name.clone_into(&mut state.sink.device_uid);
    // A local sink starts again on the new device, and counts from zero.
    if matches!(state.sink.kind, AudioSinkType::Local) {
        activity_log::ended(state, Part::Audio, activity_log::SINK_CHANGED);
    }
    if let Err(e) = state.sink.slot.set_target(node_name) {
        tracing::warn!("audio device switch failed: {e}");
        let _ = dsp_tx.send(DspToUi::Error(format!("Audio device switch failed: {e}")));
    }
}

/// Handle `UiToDsp::StartSatelliteAudioRecording`.
pub(super) fn handle_start_satellite_audio_recording(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    path: std::path::PathBuf,
) {
    // A fatal read can queue SourceStopped behind the tune ack.
    // Check ownership before opening a file or touching other taps.
    if state.wefax.handoff.is_some() && state.running && state.source.is_some() {
        handle_start_audio_recording(state, dsp_tx, path);
    } else {
        refused::debug("StartSatelliteAudioRecording", refused::NO_SATELLITE_PASS);
    }
}

/// Handle `UiToDsp::StopAudioRecording`.
pub(super) fn handle_stop_audio_recording(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    tracing::info!("stop audio recording");
    // Drop the writer — `Drop` finalizes the WAV header.
    state.recording.audio_writer = None;
    let _ = dsp_tx.send(DspToUi::AudioRecordingStopped);
}

/// Handle `UiToDsp::StopIqRecording`.
pub(super) fn handle_stop_iq_recording(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    tracing::info!("stop IQ recording");
    iq_loss::stop_recording(state, dsp_tx, None);
}

#[cfg(test)]
mod tests;
