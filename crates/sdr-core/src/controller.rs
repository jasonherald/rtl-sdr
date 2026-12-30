//! DSP thread bridge — owns all backend DSP objects and routes commands /
//! events between the UI consumer and the signal pipeline.
//!
//! Moved verbatim from `crates/sdr-ui/src/dsp_controller.rs` as part of the
//! `sdr-core` extraction (M1, see `docs/superpowers/specs/2026-04-12-sdr-core-extraction-design.md`).
//! The previous in-tree path is now owned here; the GTK UI consumes this
//! module through the [`crate::engine::Engine`] facade rather than calling
//! `spawn_dsp_thread` directly.
//!
//! The DSP thread runs a loop that:
//! 1. Checks for UI commands (non-blocking when running, blocking when stopped).
//! 2. Reads IQ samples from the active source via `Source::read_samples`.
//! 3. Processes samples through `IqFrontend` (decimation, DC blocking, FFT).
//! 4. Processes through `RxVfo` (frequency translation, resampling, channel filter).
//! 5. Processes through `RadioModule` (IF chain, demod, AF chain).
//! 6. Publishes FFT data into the [`crate::fft_buffer::SharedFftBuffer`].

use std::sync::mpsc;
use std::time::Duration;

use sdr_dsp::apt::{AptDecoder, AptLine, READY_QUEUE_CAP};
use sdr_dsp::channel::RxVfo;
use sdr_dsp::wefax::{WefaxDecoder, WefaxLine};
use sdr_pipeline::iq_frontend::{FftWindow, IqFrontend};
use sdr_pipeline::source_manager::{ReadOutcome, Source};
use sdr_radio::lrpt_decoder::{LrptDecoder, LrptDownlink};

use crate::sink_slot::{
    AudioSinkSlot, AudioSinkType, DEFAULT_NETWORK_SINK_HOST, DEFAULT_NETWORK_SINK_PORT,
    DEFAULT_NETWORK_SINK_PROTOCOL, NetworkSinkStatus,
};
use sdr_radio::RadioModule;
// `AudioSink` and `NetworkSink` are no longer used directly here —
// both live behind `AudioSinkSlot` (see `crate::sink_slot`) so the
// controller's audio path stays uniform regardless of which sink
// the user has selected.
use sdr_source_rtlsdr::RtlSdrSource;
use sdr_types::{Complex, RtlTcpConnectionState, Stereo};

use crate::fft_buffer::SharedFftBuffer;
use crate::messages::{DspToUi, ScannerMutexReason, SourceType, UiToDsp};
use crate::wav_writer::WavWriter;

/// IQ pairs in the controller's read buffer: the most one
/// `Source::read_samples` call returns, for every source (file and
/// network included). It is not the size of a USB transfer.
const IQ_READ_PAIRS: usize = 16_384;

/// Default FFT size for spectrum display.
const DEFAULT_FFT_SIZE: usize = 2048;

/// How often to emit the diagnostic `pipeline rates` log line.
/// Short enough that a regression shows up within a few seconds
/// of starting playback, long enough that the log doesn't flood
/// on busy UIs. Controller-local constant so both the reset
/// (on `Start`) and the emission site agree without a magic
/// number in either place.
const DIAG_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// Rate limit retries logged while a worker is busy with inference.
const TRANSCRIPTION_FULL_WARN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// Default FFT display rate in FPS (matches SDR++ default of 20).
/// Lower rate reduces Mesa GL driver memory pressure from per-frame
/// buffer uploads.
const DEFAULT_FFT_RATE: f64 = 20.0;

/// Default sample rate in Hz (2.0 Msps).
/// With decimation 8, effective rate = 250 kHz, matching WFM IF exactly.
/// This avoids the input resampler entirely for WFM.
const DEFAULT_SAMPLE_RATE: f64 = 2_000_000.0;

/// Default decimation ratio (2.0M / 8 = 250 kHz effective rate).
const DEFAULT_DECIMATION: u32 = 8;

/// Default center frequency in Hz (100 MHz — FM broadcast).
const DEFAULT_CENTER_FREQ: f64 = 100_000_000.0;

/// Timeout for blocking `recv` when the pipeline is stopped (ms).
const RECV_TIMEOUT_MS: u64 = 50;

/// Padding added to VFO output buffer to handle resampler edge effects.
const VFO_OUTPUT_PADDING: usize = 64;

/// RTL-SDR device index to open.
const DEVICE_INDEX: u32 = 0;

/// Legal range for the `SetDirectSampling` command's `mode`
/// argument. Mirrors the RTL2832 direct-sampling mode register:
/// `0` = off (normal tuner path), `1` = I branch, `2` = Q
/// branch. Named so the FFI validation, the controller's
/// handler, and the diagnostic message all reference the same
/// bounds — per `CodeRabbit` round 1 on PR #360.
const DIRECT_SAMPLING_MIN: i32 = 0;
const DIRECT_SAMPLING_MAX: i32 = 2;

/// Audio recording sample rate in Hz (matches `PipeWire` output).
const AUDIO_SAMPLE_RATE: u32 = 48_000;

/// Audio recording channel count (stereo).
const AUDIO_CHANNELS: u16 = 2;

/// IQ recording channel count (I + Q).
const IQ_CHANNELS: u16 = 2;

/// Spawn the DSP controller thread.
///
/// The thread owns all backend DSP objects and communicates with the UI
/// via `ui_rx` (commands from UI) and `dsp_tx` (data/status to UI). FFT
/// frames are published into `fft_shared` directly to avoid per-frame
/// allocation across thread boundaries.
///
/// Returns the spawned [`std::thread::JoinHandle`] so callers can join on
/// shutdown. The DSP thread exits on Shutdown or loss of all command senders.
///
/// `pub(crate)`: only [`crate::engine::Engine`] calls this. External
/// consumers go through the `Engine` facade.
pub(crate) fn spawn_dsp_thread(
    dsp_tx: mpsc::Sender<DspToUi>,
    ui_rx: mpsc::Receiver<UiToDsp>,
    fft_shared: std::sync::Arc<SharedFftBuffer>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("dsp-controller".into())
        .spawn(move || {
            dsp_thread_main(dsp_tx, ui_rx, fft_shared);
        })
}

/// Main function for the DSP controller thread.
///
/// Initialize the DSP state and service commands until shutdown.
#[allow(clippy::needless_pass_by_value)]
fn dsp_thread_main(
    dsp_tx: mpsc::Sender<DspToUi>,
    ui_rx: mpsc::Receiver<UiToDsp>,
    fft_shared: std::sync::Arc<SharedFftBuffer>,
) {
    tracing::info!("DSP controller thread started");

    let mut state = match DspState::new(dsp_tx.clone()) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("failed to initialize DSP state: {e}");
            let _ = dsp_tx.send(DspToUi::Error(format!("DSP init failed: {e}")));
            return;
        }
    };

    // Only this thread scans the real USB bus for Airspy units.
    state.unit_scan = unit_scan::UnitScan::connected();

    run_controller(&mut state, &dsp_tx, &ui_rx, &fft_shared);
}

/// Drain commands before reading more IQ. A shutdown ends the loop even
/// when GTK still holds command senders or has queued another command.
fn run_controller(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    ui_rx: &mpsc::Receiver<UiToDsp>,
    fft_shared: &SharedFftBuffer,
) {
    while state.shutdown_reply.is_none() {
        // A finished rtl_tcp manager cannot deliver any more IQ. Leave
        // the session available for an explicit retry, stop or takeover.
        let waiting_for_retry =
            state.source_type == SourceType::RtlTcp && state.last_rtl_tcp_state.needs_user_action();
        let cmd = if state.running && !waiting_for_retry {
            match ui_rx.try_recv() {
                Ok(cmd) => cmd,
                Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {
                    process_iq_block(state, dsp_tx, fft_shared);
                    poll_rtl_tcp_connection_state(state, dsp_tx);
                    continue;
                }
            }
        } else {
            match ui_rx.recv_timeout(Duration::from_millis(RECV_TIMEOUT_MS)) {
                Ok(cmd) => cmd,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        };
        handle_command(state, dsp_tx, cmd);
    }

    if state.running {
        source::handle_stop(state, dsp_tx);
    } else if state.source.is_some() {
        cleanup(state, dsp_tx);
    }
    if let Some(reply) = state.shutdown_reply.take() {
        let mut report = state.bias.take_shutdown_report();
        report.airspy_rate_hz = state.airspy_rate_hz;
        report.airspy_gain = state.gain.last_accepted;
        let _ = reply.send(report);
    }
}

/// Limit the time spent waiting for live IQ between command checks.
/// WAV playback does synchronous file I/O outside this wait budget.
const SOURCE_READ_WAIT: Duration = Duration::from_millis(10);

/// Poll cadence for the `rtl_tcp` connection-state check. 500 ms
/// matches the UI-side stats poll on the server panel and is fast
/// enough that "Connecting → Connected" transitions feel
/// instantaneous while keeping the per-tick state-mutex lock off
/// the IQ-block hot path.
const RTL_TCP_STATE_POLL_INTERVAL: Duration = Duration::from_millis(500);

use crate::acars_output::AcarsOutputs;

mod acars;
mod apt;
mod audio;
mod bias;
mod cluster;
mod commands;
mod gain;
mod iq_block;
mod iq_loss;
mod lrpt;
mod orbcomm;
mod radio;
mod scanner;
mod source;
mod sstv;
mod teardown;
mod transcription;
mod unit_scan;
mod wefax;

use acars::{
    AcarsHandlerOutcome, acars_decode_tap, acars_lock_rate_hz, acars_lock_rejects_geometry_change,
    apply_acars_geometry, handle_set_acars_enabled, handle_set_acars_jsonl_enabled,
    handle_set_acars_jsonl_path, handle_set_acars_network_addr, handle_set_acars_network_enabled,
    handle_set_acars_station_id,
};
use apt::apt_decode_tap;
use audio::{iq_recording_rejects_rate_change, recording_write_error_message, stop_any_recording};
use commands::handle_command;
use iq_block::process_iq_block;
use lrpt::lrpt_decode_tap;
use orbcomm::{
    ORBCOMM_STATS_INTERVAL, handle_set_orbcomm_enabled, orbcomm_decode_tap,
    orbcomm_lock_rejects_geometry_change,
};
use scanner::{apply_scanner_commands, scanner_carrier_present};
use source::{
    auto_decimation_ratio, on_tune_change, poll_rtl_tcp_connection_state, rebuild_frontend,
    rebuild_vfo_echoing, report_rate_and_span,
};
use sstv::{SstvPassStats, sstv_decode_tap};
use teardown::{
    cleanup, finish_lrpt_image, reset_imaging_decoders, reset_wefax_decoder, stop_source,
};
use transcription::stop_transcription;
use wefax::wefax_decode_tap;

// Only the unit tests drive these helpers from the controller-root scope;
// production callers live inside their own modules.
#[cfg(test)]
use sdr_dsp::wefax::WefaxState;
#[cfg(test)]
use source::{rebuild_vfo, rtl_sdr_pre_start_settings};
#[cfg(test)]
use sstv::handle_sstv_event;

/// A live satellite transfer owns the WEFAX receiver until a confirmed
/// return tune or source cleanup. Decoder resets do not release it.
#[derive(Clone, Copy)]
enum WefaxHandoff {
    /// The frequency was accepted. Any existing LRPT pixels predate it.
    Tuned,
    /// The recorder has cleared the canvas for this pass.
    Lrpt,
    /// A transient `rtl_tcp` outage delayed the return to the saved frequency.
    Reconnecting(f64),
}

/// Mutable state owned by the DSP thread.
///
/// This is a god-struct that holds every piece of DSP-thread state by
/// design — the DSP thread owns everything exclusively. The
/// `struct_excessive_bools` lint triggers at 4 bools (`running`,
/// `dc_blocking`, `invert_iq`, `scanner_muted`); splitting them
/// into an enum state machine would be a significant refactor for
/// zero runtime benefit, so suppress locally.
#[allow(clippy::struct_excessive_bools)]
struct DspState {
    source: Option<Box<dyn Source>>,
    frontend: IqFrontend,
    radio: RadioModule,
    audio_sink: AudioSinkSlot,
    /// Which sink variant is currently active. Mirror of
    /// `audio_sink.kind()` kept on the state so handlers can
    /// branch on type without matching the enum every time. Per
    /// issue #247.
    audio_sink_type: AudioSinkType,
    /// Last user-picked local audio device UID (`PipeWire` node
    /// name on Linux, `AudioDevice` UID on macOS). Empty string =
    /// system default. Persisted across sink-type swaps so a
    /// Network → Local switch reapplies the user's prior device
    /// pick instead of falling back to default.
    audio_device_uid: String,
    /// Network sink hostname. Defaults to `localhost` to match
    /// the GTK source-network panel's defaults so switching to
    /// the network sink without an explicit configure step still
    /// produces a usable bind.
    network_sink_host: String,
    /// Network sink port. Defaults to `1234` matching the
    /// existing IQ source-network port default.
    network_sink_port: u16,
    /// Network sink protocol. Defaults to TCP server.
    network_sink_protocol: sdr_types::Protocol,
    /// Latched after a terminal `write_samples` failure
    /// (`SinkError::Disconnected` / `NotRunning`) so the next
    /// audio block doesn't re-fire the same warning + status
    /// event. Cleared on every successful `audio_sink.start()`
    /// — which means a sink-type swap, a network reconfig
    /// rebuild, or a fresh engine `Start` all rearm the path.
    /// Per `CodeRabbit` round 2 on PR #351.
    audio_sink_offline: bool,
    running: bool,
    /// Set by the terminal command. Only the controller loop replies, after cleanup.
    shutdown_reply: Option<mpsc::Sender<crate::messages::ShutdownReport>>,
    center_freq: f64,
    sample_rate: f64,
    volume: f32,

    // Persisted frontend settings (restored after rebuild)
    dc_blocking: bool,
    /// IQ-imbalance correction engaged (independent of `dc_blocking`; #692).
    iq_correction: bool,
    invert_iq: bool,
    window_fn: FftWindow,
    fft_rate: f64,
    /// Master FFT compute gate. Mirrors `IqFrontend::fft_enabled` and
    /// is reapplied to any newly-built frontend so a frontend rebuild
    /// (e.g. on source switch / decimation change) doesn't silently
    /// resume the waterfall when the user had it toggled off. Driven
    /// by `UiToDsp::SetFftEnabled` (#646 / #647).
    fft_enabled: bool,
    /// Current channel bandwidth (persisted so VFO rebuilds use it, not mode default).
    bandwidth: f64,

    // RxVFO — frequency translation + resampling + channel filter
    vfo: Option<RxVfo>,
    vfo_buf: Vec<Complex>,
    vfo_offset: f64,

    // Source type and configuration
    /// Rate used on the next open, including any temporary geometry lock.
    configured_sample_rate: f64,
    /// Keep preferences on the controller thread so a quick switch away
    /// and back observes the last accepted edit even before GTK handles it.
    airspy_rate_hz: Option<f64>,
    rtl_rate_hz: f64,
    source_id: crate::messages::SourceSelectionId,
    #[cfg(test)]
    source_factory: Option<fn(SourceType) -> Box<dyn Source>>,
    source_type: SourceType,
    network_host: String,
    network_port: u16,
    network_protocol: sdr_types::Protocol,
    /// Role the `rtl_tcp` client requests in its `ClientHello`.
    /// Default `Role::Control` matches the pre-#392 single-
    /// client flow every legacy client assumes; UI flips this
    /// to `Role::Listen` when the user picks the Listen option
    /// in the connection-role combo row. Per #396.
    rtl_tcp_requested_role: sdr_server_rtltcp::extension::Role,
    /// Pre-shared key (#394) to send eagerly on `rtl_tcp`
    /// connect. `None` disables the auth gate; `Some(bytes)`
    /// activates the eager-auth path. Per #396.
    rtl_tcp_auth_key: Option<Vec<u8>>,
    file_path: std::path::PathBuf,
    /// Loop-on-EOF flag for the file playback source. Default
    /// `false` (stop at EOF). Updated by `UiToDsp::SetFileLooping`
    /// and applied both to the currently-running source (if any)
    /// and to the newly-opened source when the source is rebuilt
    /// from a path or source-type change. Per issue #236.
    file_looping: bool,
    /// Power preferences and acknowledgements for the current USB session.
    bias: bias::Power,
    /// Lists the connected Airspy units on a thread of its own.
    unit_scan: unit_scan::UnitScan,
    /// Upconverter offset in Hz — replayed to the source on every
    /// open so the setting survives stop/start (#848 phase 4).
    converter_offset_hz: f64,
    /// Selection for the next Airspy open.
    airspy_unit: crate::messages::AirspyUnit,
    /// RTL-SDR direct-sampling mode (0 = disabled, 1 = I, 2 = Q).
    direct_sampling_mode: i32,
    /// RTL-SDR tuner offset-tuning toggle (E4000-only, harmless
    /// no-op on other tuners). Per issue `#551`.
    offset_tuning_enabled: bool,
    /// RTL2832U digital AGC (separate from the tuner AGC tracked
    /// by `tuner_agc_auto`). Per issue `#551`.
    rtl_agc_enabled: bool,
    /// Tuner gain mode — `true` = automatic (AGC), `false` =
    /// manual (caller-supplied gain). Per issue `#551`.
    tuner_agc_auto: bool,
    gain: gain::Preferences,
    /// Manual tuner gain in tenths of a dB (librtlsdr units).
    /// Only meaningful when `tuner_agc_auto` is `false` — applied
    /// unconditionally on replay because librtlsdr ignores it
    /// while AGC is on. Per issue `#551`.
    tuner_gain_tenths_db: i32,
    /// Manual gain index for `UiToDsp::SetGainByIndex` (FFI-side
    /// alternative to `tuner_gain_tenths_db`). `None` until the
    /// caller has explicitly chosen one — replay skipped while
    /// `None`. Per issue `#551`.
    tuner_gain_index: Option<u32>,
    /// Clock PPM correction. Per issue `#551`.
    ppm_correction: i32,

    // Pre-allocated buffers
    iq_buf: Vec<Complex>,
    processed_buf: Vec<Complex>,
    fft_buf: Vec<f32>,
    audio_buf: Vec<Stereo>,

    // Recording state
    audio_writer: Option<WavWriter>,
    iq_writer: Option<WavWriter>,
    iq_loss: iq_loss::Status,
    /// The time as the loss status sees it.
    clock: iq_loss::Clock,

    /// Transcription audio tap — when Some, audio is copied to this channel.
    transcription_tx: Option<std::sync::mpsc::SyncSender<sdr_transcription::TranscriptionInput>>,
    /// Current confirmed visit, retained if transcription starts mid-call.
    transcript_owner: sdr_transcription::TranscriptOwner,
    transcript_boundary_pending: bool,
    /// At least one PCM block reached the worker since the last boundary.
    transcript_pcm_sent: bool,

    /// Generic audio tap — when Some, post-demod audio is downsampled
    /// to 16 kHz mono f32 and dropped into this channel. Distinct
    /// from `transcription_tx` so embedders can receive
    /// recognizer-ready samples without pulling in the
    /// sdr-transcription dependency.
    audio_tap_tx: Option<std::sync::mpsc::SyncSender<Vec<f32>>>,

    /// Decimation phase carried across `stereo_48k_to_mono_16k`
    /// calls on the audio tap path. Without it, successive DSP
    /// blocks whose lengths aren't multiples of 3 would produce
    /// duplicate / dropped samples at block boundaries. Reset on
    /// `EnableAudioTap` so a fresh session starts at phase 0. Per
    /// `CodeRabbit` round 1 on PR #349.
    audio_tap_phase: usize,

    /// Last known squelch gate state, used by the SCANNER edge detector
    /// to emit one `ScannerEvent::SquelchEdge` per transition instead
    /// of one per audio chunk. Initialized to `Closed` (matches
    /// `IfChain`'s initial closed state). Reset on tune / mode /
    /// bandwidth boundaries so a fresh open at the new channel always
    /// emits an Open edge. Per `CodeRabbit` round 1 on PR #558 — the
    /// scanner ↔ transcription mutex removal exposed that the same
    /// field used to be reset by `EnableTranscription` /
    /// `DisableTranscription`, which now perturbs the scanner's edge
    /// detection. The transcription tap has its own
    /// `transcription_squelch_was_open` tracker below.
    scanner_squelch: sdr_scanner::SquelchState,

    /// Last known squelch gate state, used by the TRANSCRIPTION audio
    /// tap to decide when to emit `TranscriptionInput::SquelchOpened`
    /// / `SquelchClosed` edge messages. Independent of
    /// `scanner_squelch` so toggling the transcription tap (which
    /// resets this tracker) doesn't fire a spurious scanner edge on
    /// the next block. Per `CodeRabbit` round 1 on PR #558.
    transcription_squelch_was_open: bool,

    /// Last observed CTCSS sustained-gate state, used to emit
    /// `DspToUi::CtcssSustainedChanged` only on edges so the UI
    /// status indicator can subscribe without the channel being
    /// flooded at detector-window rate. Initialized to `false` to
    /// match the detector's initial closed state.
    ctcss_was_sustained: bool,

    /// Diagnostic: total stereo frames handed to the audio sink
    /// since the last `Start`. Paired with `diag_log_at` to emit
    /// a periodic `info` log so we can confirm the pipeline is
    /// actually producing audio without flooding the log every
    /// DSP block.
    audio_frames_written: u64,
    /// Diagnostic: total IQ samples read from the source since
    /// the last `Start`. Logged alongside `audio_frames_written`
    /// so the ratio (expected: `source_sample_rate /
    /// audio_sample_rate`) makes USB-vs-DSP bottlenecks visible.
    iq_samples_read: u64,
    /// Next wall-clock deadline for the periodic diagnostic log.
    diag_log_at: std::time::Instant,

    /// Most recent warning about a pending channel change or squelch edge.
    transcription_full_warn_at: std::time::Instant,
    /// Count of warnings suppressed by the throttle since the
    /// last emitted warning. Logged alongside the next warn so
    /// the operator can see how bad the backpressure burst was
    /// rather than "one per second forever" obscuring the
    /// magnitude.
    transcription_full_suppressed: u32,

    /// Last observed voice-squelch open state. Mirrors the CTCSS
    /// tracker pattern — we only emit edge events, and the UI
    /// status indicator subscribes to those. The initial value
    /// intentionally starts as `true` to match the `Off` default
    /// (gate permanently open); the first real edge fires when
    /// the user picks Syllabic or Snr and the fresh detector
    /// reports closed.
    voice_squelch_was_open: bool,

    /// Last emitted `rtl_tcp` connection state. Edge-filters the
    /// `DspToUi::RtlTcpConnectionState` emissions so we don't
    /// flood the channel at poll cadence when the state is static
    /// (Connected for a long session, Retrying between attempts,
    /// etc.). Initialized to `Disconnected` — matches the initial
    /// UI render and the state of a freshly-constructed
    /// `RtlTcpSource` before its first `start()`.
    last_rtl_tcp_state: RtlTcpConnectionState,
    /// Next wall-clock deadline for polling the active source's
    /// connection state. We poll at ~2 Hz (500 ms) rather than on
    /// every IQ block because the underlying state is a
    /// `Mutex<ConnectionState>` lock — cheap but not free, and the
    /// UI cadence doesn't need sub-second resolution to render the
    /// "Connecting… / Connected / Retrying in N s" text.
    rtl_tcp_poll_at: std::time::Instant,

    /// Scanner state machine. Fed sample ticks + squelch edges
    /// from the IQ loop + UI command events from `handle_command`.
    /// Emitted commands are applied inline via
    /// `apply_scanner_commands`.
    scanner: sdr_scanner::Scanner,
    cluster: Option<cluster::Session>,
    last_range_session: Option<u64>,
    /// Cache of the last-pushed `ScannerChannel` list — read by
    /// `emit_scanner_active_channel` when building the
    /// `DspToUi::ScannerActiveChannelChanged` payload, since the
    /// scanner itself emits only the `ChannelKey` and the UI
    /// payload needs the full freq/demod/bandwidth/name tuple.
    scanner_channels: Vec<sdr_scanner::ScannerChannel>,
    /// Scanner-driven audio mute flag. Set by
    /// `ScannerCommand::MuteAudio(true)` during Retuning /
    /// Dwelling / Hanging phases, cleared on Listening entry.
    /// When `true`, the audio-sink write path fills `audio_buf`
    /// with silence in-place so the user hears nothing during
    /// retune / no-activity windows while the DSP chain still
    /// runs (squelch edges still fire → scanner state machine
    /// stays live).
    scanner_muted: bool,
    /// Ignore carrier reports from the old tune until a hop succeeds.
    scanner_retune_failed: bool,

    /// NOAA APT decode tap: its decoder and scratch buffers.
    apt: apt::State,
    /// Meteor-M LRPT decode tap: its decoder, image handle and downlink.
    lrpt: lrpt::State,
    /// ISS SSTV decode tap: its decoder, image handle and pass statistics.
    sstv: sstv::State,
    /// HF radiofax (WEFAX) decode tap: its decoder, image handle and presence check.
    wefax: wefax::State,
    /// ACARS: the channel bank, the airband lock and the outputs.
    acars: acars::State,
    /// Orbcomm decode tap: the channel bank and what it was built for.
    orbcomm: orbcomm::State,
}

impl DspState {
    /// Both scan modes own the receiver, including a paused sequential scan.
    fn scanner_active(&self) -> bool {
        self.scanner.is_enabled() || self.cluster.is_some()
    }

    // One flat struct literal initializing every controller field —
    // splitting it would need Default impls the DSP members can't
    // provide.
    #[allow(clippy::too_many_lines)]
    fn new(dsp_tx: mpsc::Sender<DspToUi>) -> Result<Self, String> {
        let frontend = IqFrontend::new(
            DEFAULT_SAMPLE_RATE,
            DEFAULT_DECIMATION,
            DEFAULT_FFT_SIZE,
            FftWindow::Nuttall,
            true, // DC blocking on by default
        )
        .map_err(|e| format!("IqFrontend init: {e}"))?;

        let radio =
            RadioModule::with_default_rate().map_err(|e| format!("RadioModule init: {e}"))?;
        let initial_bandwidth = radio.demod_config().default_bandwidth;

        // The RxVfo and RadioModule input rate are configured in open_source()
        // once we know the actual effective sample rate from the hardware.

        Ok(Self {
            source: None,
            frontend,
            radio,
            audio_sink: AudioSinkSlot::local_default(),
            audio_sink_type: AudioSinkType::Local,
            audio_device_uid: String::new(),
            network_sink_host: DEFAULT_NETWORK_SINK_HOST.to_string(),
            network_sink_port: DEFAULT_NETWORK_SINK_PORT,
            network_sink_protocol: DEFAULT_NETWORK_SINK_PROTOCOL,
            audio_sink_offline: false,
            running: false,
            shutdown_reply: None,
            center_freq: DEFAULT_CENTER_FREQ,
            sample_rate: DEFAULT_SAMPLE_RATE,
            configured_sample_rate: DEFAULT_SAMPLE_RATE,
            airspy_rate_hz: None,
            rtl_rate_hz: DEFAULT_SAMPLE_RATE,
            source_id: crate::messages::SourceSelectionId::default(),
            #[cfg(test)]
            source_factory: None,
            volume: 1.0,
            dc_blocking: true,
            iq_correction: false,
            invert_iq: false,
            window_fn: FftWindow::Nuttall,
            fft_rate: DEFAULT_FFT_RATE,
            // Default-on so existing setup paths that don't explicitly
            // toggle the gate keep historical behavior. UI is the only
            // caller that turns this off (Display sidebar toggle for
            // #646; window-minimize handler for #647).
            fft_enabled: true,
            bandwidth: initial_bandwidth,
            vfo: None,
            vfo_buf: Vec::new(),
            vfo_offset: 0.0,
            source_type: SourceType::RtlSdr,
            network_host: "127.0.0.1".to_string(),
            network_port: 1234,
            network_protocol: sdr_types::Protocol::TcpClient,
            rtl_tcp_requested_role: sdr_server_rtltcp::extension::Role::Control,
            rtl_tcp_auth_key: None,
            file_path: std::path::PathBuf::new(),
            file_looping: false,
            bias: bias::Power::new(),
            unit_scan: unit_scan::UnitScan::unavailable(),
            converter_offset_hz: 0.0,
            airspy_unit: crate::messages::AirspyUnit::default(),
            direct_sampling_mode: 0,
            offset_tuning_enabled: false,
            rtl_agc_enabled: false,
            tuner_agc_auto: false,
            gain: gain::Preferences::default(),
            tuner_gain_tenths_db: 0,
            tuner_gain_index: None,
            ppm_correction: 0,
            iq_buf: vec![Complex::default(); IQ_READ_PAIRS],
            processed_buf: vec![Complex::default(); IQ_READ_PAIRS],
            fft_buf: vec![0.0; DEFAULT_FFT_SIZE],
            audio_buf: Vec::new(),
            audio_writer: None,
            iq_writer: None,
            iq_loss: iq_loss::Status::default(),
            clock: std::time::Instant::now,
            transcription_tx: None,
            transcript_owner: None,
            transcript_boundary_pending: false,
            transcript_pcm_sent: false,
            audio_tap_tx: None,
            audio_tap_phase: 0,
            scanner_squelch: sdr_scanner::SquelchState::Closed,
            transcription_squelch_was_open: false,
            ctcss_was_sustained: false,
            voice_squelch_was_open: true,
            audio_frames_written: 0,
            iq_samples_read: 0,
            diag_log_at: std::time::Instant::now(),
            transcription_full_warn_at: std::time::Instant::now(),
            transcription_full_suppressed: 0,
            last_rtl_tcp_state: RtlTcpConnectionState::Disconnected,
            rtl_tcp_poll_at: std::time::Instant::now(),
            scanner: sdr_scanner::Scanner::new(),
            cluster: None,
            last_range_session: None,
            scanner_channels: Vec::new(),
            scanner_muted: false,
            scanner_retune_failed: false,
            apt: apt::State::default(),
            lrpt: lrpt::State::default(),
            sstv: sstv::State::default(),
            wefax: wefax::State::default(),
            acars: acars::State::new(dsp_tx)?,
            orbcomm: orbcomm::State::default(),
        })
    }
}

// ---------------------------------------------------------------------------
// ACARS output helpers + handlers (Issue #578)
// ---------------------------------------------------------------------------

/// Default UDP feeder address for the airframes.io public
/// feed. Used when the network output is enabled without an
/// explicit address.
const ACARS_NETWORK_DEFAULT_ADDR: &str = "feed.airframes.io:5550";

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::cast_precision_loss)]
mod tests;
