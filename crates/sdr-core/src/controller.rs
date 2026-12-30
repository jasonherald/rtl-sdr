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

use crate::sink_slot::{AudioSinkSlot, AudioSinkType, NetworkSinkStatus};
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
            state.source_type == SourceType::RtlTcp && state.rtl_tcp.last_state.needs_user_action();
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
        report.airspy_rate_hz = state.rates.airspy_hz;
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
/// `scanner_muted`, `scanner_retune_failed`, `ctcss_was_sustained`,
/// `voice_squelch_was_open`); splitting them
/// into an enum state machine would be a significant refactor for
/// zero runtime benefit, so suppress locally.
#[allow(clippy::struct_excessive_bools)]
struct DspState {
    source: Option<Box<dyn Source>>,
    frontend: IqFrontend,
    radio: RadioModule,
    /// Where the audio goes: the sink in use, and the settings of both kinds of sink.
    sink: audio::Sink,
    running: bool,
    /// Set by the terminal command. Only the controller loop replies, after cleanup.
    shutdown_reply: Option<mpsc::Sender<crate::messages::ShutdownReport>>,
    center_freq: f64,
    sample_rate: f64,
    volume: f32,

    // Persisted frontend settings (restored after rebuild)
    /// IQ conditioning that the user chose, applied again to every rebuilt front end.
    conditioning: source::Conditioning,
    /// FFT settings that the user chose, applied again to every rebuilt front end.
    fft: source::Fft,
    /// Current channel bandwidth (persisted so VFO rebuilds use it, not mode default).
    bandwidth: f64,

    // RxVFO — frequency translation + resampling + channel filter
    vfo: Option<RxVfo>,
    vfo_buf: Vec<Complex>,
    vfo_offset: f64,

    // Source type and configuration
    /// The sample rate of the next open, and the rate chosen for each kind of receiver.
    rates: source::Rates,
    source_id: crate::messages::SourceSelectionId,
    #[cfg(test)]
    source_factory: Option<fn(SourceType) -> Box<dyn Source>>,
    source_type: SourceType,
    /// Address of the network IQ source.
    network: source::Network,
    /// The `rtl_tcp` client: what it asks of the server, and its last reported connection state.
    rtl_tcp: source::RtlTcp,
    /// The file playback source: its path and whether it loops.
    file: source::File,
    /// Power preferences and acknowledgements for the current USB session.
    bias: bias::Power,
    /// Lists the connected Airspy units on a thread of its own.
    unit_scan: unit_scan::UnitScan,
    /// Upconverter offset in Hz — replayed to the source on every
    /// open so the setting survives stop/start (#848 phase 4).
    converter_offset_hz: f64,
    /// Selection for the next Airspy open.
    airspy_unit: crate::messages::AirspyUnit,
    /// Settings of an RTL-SDR, replayed to the source on every open.
    rtl: source::Rtl,
    gain: gain::Preferences,

    // Pre-allocated buffers
    iq_buf: Vec<Complex>,
    processed_buf: Vec<Complex>,
    fft_buf: Vec<f32>,
    audio_buf: Vec<Stereo>,

    // Recording state
    /// The WAV writers of the audio and IQ recordings that are running.
    recording: audio::Recording,
    iq_loss: iq_loss::Status,
    /// The time as the loss status sees it.
    clock: iq_loss::Clock,

    /// The transcription tap: its channel to the worker and what it has sent.
    transcription: transcription::State,

    /// The generic audio tap: its channel and its decimation phase.
    audio_tap: audio::Tap,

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
    /// `transcription.squelch_was_open` tracker below.
    scanner_squelch: sdr_scanner::SquelchState,

    /// Last observed CTCSS sustained-gate state, used to emit
    /// `DspToUi::CtcssSustainedChanged` only on edges so the UI
    /// status indicator can subscribe without the channel being
    /// flooded at detector-window rate. Initialized to `false` to
    /// match the detector's initial closed state.
    ctcss_was_sustained: bool,

    /// Counters and the deadline of the periodic diagnostic log.
    diag: iq_block::Diagnostics,

    /// Last observed voice-squelch open state. Mirrors the CTCSS
    /// tracker pattern — we only emit edge events, and the UI
    /// status indicator subscribes to those. The initial value
    /// intentionally starts as `true` to match the `Off` default
    /// (gate permanently open); the first real edge fires when
    /// the user picks Syllabic or Snr and the fresh detector
    /// reports closed.
    voice_squelch_was_open: bool,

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
            sink: audio::Sink::new(),
            running: false,
            shutdown_reply: None,
            center_freq: DEFAULT_CENTER_FREQ,
            sample_rate: DEFAULT_SAMPLE_RATE,
            rates: source::Rates::new(),
            source_id: crate::messages::SourceSelectionId::default(),
            #[cfg(test)]
            source_factory: None,
            volume: 1.0,
            conditioning: source::Conditioning::new(),
            fft: source::Fft::new(),
            bandwidth: initial_bandwidth,
            vfo: None,
            vfo_buf: Vec::new(),
            vfo_offset: 0.0,
            source_type: SourceType::RtlSdr,
            network: source::Network::new(),
            rtl_tcp: source::RtlTcp::new(),
            file: source::File::new(),
            bias: bias::Power::new(),
            unit_scan: unit_scan::UnitScan::unavailable(),
            converter_offset_hz: 0.0,
            airspy_unit: crate::messages::AirspyUnit::default(),
            rtl: source::Rtl::new(),
            gain: gain::Preferences::default(),
            iq_buf: vec![Complex::default(); IQ_READ_PAIRS],
            processed_buf: vec![Complex::default(); IQ_READ_PAIRS],
            fft_buf: vec![0.0; DEFAULT_FFT_SIZE],
            audio_buf: Vec::new(),
            recording: audio::Recording::new(),
            iq_loss: iq_loss::Status::default(),
            clock: std::time::Instant::now,
            transcription: transcription::State::new(),
            audio_tap: audio::Tap::new(),
            scanner_squelch: sdr_scanner::SquelchState::Closed,
            ctcss_was_sustained: false,
            voice_squelch_was_open: true,
            diag: iq_block::Diagnostics::new(),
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
