//! Message types for communication between the DSP thread and the UI thread.

use sdr_dsp::voice_squelch::VoiceSquelchMode;
// Re-export so downstream crates that match on the `DspToUi::AptLine`
// variant can reach the payload type without taking a direct
// `sdr-dsp` dep.
pub use sdr_dsp::apt::AptLine;
// Re-export so downstream crates that match on `DspToUi::WefaxState`
// can reach the status enum without taking a direct `sdr-dsp` dep.
pub use sdr_dsp::wefax::WefaxState;
pub use sdr_pipeline::source_manager::IqLoss;
use sdr_radio::{DeemphasisMode, af_chain::CtcssMode};
use sdr_types::{DemodMode, Protocol, RtlTcpConnectionState};

/// One completion per WAV. Count gaps between writes and a final overrun.
/// A receiver that cannot count them reports how often a gap may have
/// occurred.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IqRecordingSummary {
    pub lost: IqLoss,
    /// Places in the WAV where samples may be missing, for a receiver
    /// that cannot count what it lost: the times its continuity marker
    /// changed between two blocks of this WAV (#1215).
    pub possible_gaps: u64,
    pub write_error: Option<String>,
}

impl IqRecordingSummary {
    /// What the user is told when the WAV closes, if anything. A count of
    /// lost pairs says more than a possible gap, so it comes first.
    #[must_use]
    pub fn warning(&self) -> Option<String> {
        let counted = (self.lost != IqLoss::default()).then(|| {
            format!(
                "Reported IQ pair losses — driver {}, queue {}",
                self.lost.driver, self.lost.bridge
            )
        });
        let also = if counted.is_some() { " also" } else { "" };
        let possible = match self.possible_gaps {
            0 => None,
            1 => Some(format!("The receiver{also} reported 1 possible gap")),
            gaps => Some(format!("The receiver{also} reported {gaps} possible gaps")),
        };
        let found = match (&counted, &possible) {
            (None, None) => return self.write_error.clone(),
            (Some(_), _) => "IQ recording has gaps",
            (None, Some(_)) => "IQ recording may have gaps",
        };
        let action = self.write_error.as_deref().unwrap_or(found).to_owned();
        let parts = [Some(action), counted, possible];
        Some(parts.into_iter().flatten().collect::<Vec<_>>().join(". "))
    }
}

use crate::sink_slot::{AudioSinkType, NetworkSinkStatus};
mod range;
pub use range::{
    RangeEvent, RangeEventKind, RangeEvents, RangeHit, RangePreflightError, RangePreview,
    RangeProgress, RangeReceiver, RangeRequest, RangeTones,
};
pub(crate) use range::{RangeOutput, validate_bands};
mod cluster;
pub use cluster::{ClusterEvent, ClusterSpeech, ClusterStatus, ClusterWindowRequest};

/// Why the scanner↔recording mutex fired. Surfaced to the UI
/// via `DspToUi::ScannerMutexStopped` so the appropriate toast
/// can be shown.
///
/// Scanner ↔ transcription mutex was removed — the two are
/// designed to coexist as of PR #558 (issue #517 emits
/// per-channel markers in the transcript log when the scanner
/// hops). The two surviving variants cover the recording leg,
/// which still mutexes with both scanner activation and
/// transcription start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScannerMutexReason {
    /// Scanner activation stopped a running recording.
    RecordingStoppedForScanner,
    /// Recording start stopped an active scanner.
    ScannerStoppedForRecording,
}

/// Receiver settings after the last scanner hop and before any command
/// queued behind the explicit stop. A frequency-only tune inherits the
/// mode, filter and gates from this snapshot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScannerTune {
    pub center_hz: f64,
    pub vfo_hz: f64,
    pub mode: DemodMode,
    pub bandwidth: f64,
    pub ctcss: CtcssMode,
    pub ctcss_sustained: bool,
    pub voice_squelch: VoiceSquelchMode,
    pub voice_squelch_open: bool,
}

/// How the SSTV decoder found an image's start — and so how sure it is
/// of the mode. Carried by [`DspToUi::SstvVisDetected`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SstvImageStart {
    /// A decoded VIS header named the mode.
    Vis,
    /// The header's leaders arrived but its VIS bits were lost; the
    /// decoder assumed the last mode it decoded (slowrx `VisFallback`).
    LostVis,
    /// No header was heard; the decoder recognised the last mode's
    /// line-sync rhythm (slowrx `SyncStart`) — a fully faded header, or a
    /// transmission joined mid-image.
    SyncRhythm,
}

/// Why the current WEFAX reception could not yield to a satellite pass.
#[derive(Debug, thiserror::Error)]
pub enum SatelliteTuneError {
    #[error("Source stopped before satellite handoff")]
    Stopped,
    #[error("Receiver is locked by another decoder")]
    Locked,
    #[error("No active source")]
    NoSource,
    #[error("Satellite tune failed: {}", .0.cause())]
    Source(#[from] sdr_types::SourceError),
}

impl SatelliteTuneError {
    /// The radio lost the tune or the reader could not resume. The DSP
    /// stops streaming and GTK must avoid re-arming other decoders.
    #[must_use]
    pub fn stops_playback(&self) -> bool {
        matches!(
            self,
            Self::Source(
                sdr_types::SourceError::TuneRestoreFailed { .. }
                    | sdr_types::SourceError::ReadFailed(_)
                    | sdr_types::SourceError::Disconnected { .. }
            )
        )
    }

    /// Why, for a text that has named the tune.
    #[must_use]
    pub fn cause(&self) -> String {
        match self {
            Self::Source(error) => error.cause(),
            other => other.to_string(),
        }
    }

    /// The receiver is gone, and the DSP has sent the one message that
    /// says so. GTK acts on the reply and shows no text for it.
    #[must_use]
    pub fn already_told(&self) -> bool {
        matches!(
            self,
            Self::Source(sdr_types::SourceError::Disconnected { .. })
        )
    }
}

/// The text for a WEFAX scan that ends with a refused tune. `reason` is the
/// error of [`DspToUi::WefaxTuneResult`].
#[must_use]
pub fn wefax_scan_stopped(reason: &str) -> String {
    format!("WEFAX scan stopped. {reason}")
}

/// The last accepted geometry when a manual center request was refused.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TuneRejection {
    pub requested_hz: f64,
    pub center_hz: f64,
    pub vfo_hz: f64,
}

/// Messages sent from the DSP pipeline thread to the UI main loop.
#[derive(Debug)]
pub enum DspToUi {
    /// Ordered with sequential hops and stop acknowledgements.
    ClusterScanner(ClusterStatus),
    /// New FFT magnitude data ready for display.
    FftData(Vec<f32>),
    /// Updated SNR measurement in dB.
    SignalLevel(f32),
    /// A non-fatal error occurred in the pipeline.
    Error(String),
    /// A released receiver needs attention even after another source opens:
    /// its release failed, or its connection was lost while antenna power
    /// was on or unknown. Kept for the warnings at quit.
    ReceiverReleaseFailed(String),
    /// Fatal RX failure. The outcome of releasing the device is separate.
    /// Also a lost connection to a receiver whose antenna power was off:
    /// then nothing more is reported about its release.
    ReceiverFailed(String),
    /// Echo the effective value even if the tuner rejected an edit.
    ConverterOffsetApplied { requested_hz: f64, active_hz: f64 },
    /// The inversion of every spectrum frame from now on. Frames with the
    /// other one, and what was drawn from them, are mirrored to these.
    IqInversionApplied(bool),
    /// Only a live tune can start a one-pass WEFAX dwell.
    WefaxTuneResult {
        id: u64,
        result: Result<(), String>,
        /// The error is a lost connection that has a message of its own.
        told: bool,
    },
    /// The source has stopped (device disconnected, EOF, etc.).
    /// Includes any LRPT pixels detached before decoder cleanup.
    SourceStopped(Option<sdr_radio::lrpt_image::LrptImage>),
    /// Final rows have been flushed on the DSP thread. One reply for
    /// each scheduled `FinalizeLrptPass`, in command order.
    LrptPassFinalized(Option<sdr_radio::lrpt_image::LrptImage>),
    /// Result of the single outstanding WEFAX-to-satellite retune.
    SatelliteTuneResult(Result<(), SatelliteTuneError>),
    /// One reply per manual center request, before its VFO echo. Success
    /// means the source accepted the request. For `rtl_tcp` this includes a
    /// queued command. File and raw network inputs only change their label.
    TuneResult {
        id: u64,
        result: Result<(), TuneRejection>,
    },
    /// The live source accepted the frequency saved before the pass.
    SatelliteTuneRestored,
    /// The effective sample rate changed (after decimation, device reconfiguration).
    SampleRateChanged(f64),
    /// Device information string (e.g., tuner name, USB descriptor).
    DeviceInfo(String),
    /// Tuner gain values in display units for this source selection.
    GainList {
        source_id: SourceSelectionId,
        gains: Vec<f64>,
    },
    /// Last complete Airspy preference after a user edit.
    AirspyGainResult {
        id: GainEditId,
        gain: AirspyGain,
        outcome: GainOutcome,
    },
    /// The opened device's supported sample rates in Hz, sent after
    /// start. Lets the UI swap its static rate model for the
    /// device-reported one (Airspy R2 and Mini differ). Per #848
    /// phase 5.
    SampleRateList {
        /// Source selection that initiated this open.
        source_id: SourceSelectionId,
        /// The device's supported rates in firmware order.
        rates: Vec<f64>,
        /// The rate the pipeline is actually running (the source may
        /// clamp a persisted request to the nearest supported value)
        /// so the UI can select the matching entry.
        current_hz: f64,
    },
    /// Completion of an Airspy rate edit, including refusals. The selector
    /// uses raw Hz, independently of the decimated status readout.
    AirspyRateResult {
        source_id: SourceSelectionId,
        id: RateEditId,
        current_hz: f64,
        accepted: bool,
    },
    /// Serial numbers of the connected Airspy devices, answering
    /// [`UiToDsp::RefreshAirspyDevices`]. Per #848 phase 5.
    AirspyDeviceList(Result<Vec<u64>, String>),
    /// Controller acknowledgement for the displayed receiver and session.
    BiasTeeStatus(BiasTeeStatus),
    /// Persist only acknowledged changes and explicit revocations.
    BiasPreferencesChanged(BiasPreferences),
    /// Raw (pre-decimation) sample rate for spectrum display bandwidth.
    DisplayBandwidth(f64),
    /// Audio recording started (contains the file path for display).
    AudioRecordingStarted(std::path::PathBuf),
    /// Audio recording stopped.
    AudioRecordingStopped,
    /// IQ recording started (contains the file path for display).
    IqRecordingStarted(std::path::PathBuf),
    /// Final IQ loss is reported even when no more callbacks arrive.
    IqRecordingStopped(IqRecordingSummary),
    /// Receiver totals are independent of the current recording.
    IqLossChanged {
        source_id: SourceSelectionId,
        lost: IqLoss,
    },
    /// Demodulator mode changed. Emitted when `UiToDsp::SetDemodMode`
    /// actually changes the active demod mode (edge detection — not
    /// emitted if the requested mode matches the current mode). The
    /// transcript panel subscribes to this to stop any active
    /// transcription session (band change = new session boundary) and
    /// to re-run Auto Break row visibility rules.
    DemodModeChanged(DemodMode),
    /// Channel bandwidth changed. Emitted from the controller's
    /// `SetBandwidth` handler after the new value has been applied
    /// to `state.vfo`, `state.radio`, and `state.bandwidth`. Lets
    /// the Radio sidebar panel's bandwidth spin row reflect drags
    /// initiated from the spectrum VFO handles — without this, the
    /// spin row would go stale relative to the DSP and confuse the
    /// user about the active filter width.
    ///
    /// Emitted on every successful `SetBandwidth` application, not
    /// edge-filtered — the spin row's `set_value` is idempotent
    /// when called with its current value, so the cost is
    /// negligible and emitting unconditionally keeps the controller
    /// free of per-field before/after comparisons.
    BandwidthChanged(f64),
    /// Exactly one ordered reply per explicit `Tune` or `SetVfoOffset`.
    /// Carries the actual VFO offset in Hz even on refusal or no change.
    /// It does not establish whether the hardware accepted the center.
    VfoOffsetChanged(f64),
    /// An automatic retune or a narrower passband changed the VFO.
    /// This notification cannot acknowledge a queued GTK command.
    VfoOffsetAdjusted(f64),
    /// CTCSS sustained-gate state changed. Emitted only on edges
    /// (closed → open / open → closed), not per-window, so the UI
    /// status indicator can subscribe without flooding the channel.
    /// Always `false` when CTCSS is currently `Off`.
    CtcssSustainedChanged(bool),
    /// Voice-squelch gate state changed. Same edge-triggered
    /// contract as `CtcssSustainedChanged`: only emitted on
    /// closed→open / open→closed transitions. Always `true`
    /// when voice squelch is `Off` (the gate is permanently
    /// open in that mode, so the edge is just a one-shot at
    /// mode-entry that the controller handles by resetting the
    /// tracker).
    VoiceSquelchOpenChanged(bool),
    /// Connection-lifecycle state for the currently active
    /// `rtl_tcp` client source. Emitted only on **edge** — when
    /// the projected `RtlTcpConnectionState` differs from the
    /// previous snapshot — so the UI can subscribe without
    /// flooding the channel at the poll cadence. Controller also
    /// emits `Disconnected` when the active source type is not
    /// `RtlTcp`, so the UI status row can rely on receiving that
    /// value to reset on source-type changes without needing a
    /// separate "hide the row" signal.
    RtlTcpConnectionState(RtlTcpConnectionState),
    /// Lifecycle/health update for the network audio sink.
    /// Emitted on switch boundaries (`Active` / `Inactive`) and
    /// on startup or write failure (`Error`). Hosts use it to
    /// drive a status row in the audio settings panel — green
    /// when streaming, red with the message on failure. Per
    /// issue #247.
    NetworkSinkStatus(NetworkSinkStatus),
    // --- Scanner (#317) ---
    /// One ordered reply per explicit `SetScannerEnabled(false)`, including
    /// redundant stops. All hops from that scan precede this message.
    ScannerStopped(ScannerTune),
    /// The scanner selected this target but the receiver rejected it.
    /// Lockout still applies to the selected target. Keep the last real tune.
    ScannerRetuneFailed(sdr_scanner::ChannelKey),
    /// The receiver lost the previous tune and the controller is stopping.
    /// `None` when a lost connection has already been reported.
    ScannerTuneLost(Option<String>),
    /// Scanner's active channel changed. UI uses this to sync
    /// the frequency selector, spectrum center, status bar,
    /// demod dropdown, and bandwidth row. `key = None` means
    /// scanner went idle (clear the display).
    ScannerActiveChannelChanged {
        key: Option<sdr_scanner::ChannelKey>,
        freq_hz: u64,
        demod_mode: sdr_types::DemodMode,
        bandwidth: f64,
        name: String,
        /// Per-channel CTCSS mode. `None` on the channel means
        /// "no channel-level override"; the scanner applies Off
        /// to the engine in that case, and the UI mirrors that
        /// by setting the CTCSS row to Off. `Some(mode)` maps
        /// directly.
        ctcss: Option<CtcssMode>,
        /// Per-channel voice-squelch mode. `Some(mode)` is in force
        /// for this visit and shown on the voice-squelch widget.
        /// `None` means "don't override": the user's own setting is
        /// in force and shown, also after a channel that had one.
        voice_squelch: Option<VoiceSquelchMode>,
    },
    /// Scanner phase transition — UI updates the state label.
    ScannerStateChanged(sdr_scanner::ScannerState),
    /// Rotation exhausted because all channels are absent or
    /// locked out. UI surfaces a toast before the sidebar
    /// display resets.
    ScannerEmptyRotation,
    /// Scanner stopped recording/transcription (or vice versa)
    /// via the mutex. UI shows a toast describing the
    /// transition.
    ScannerMutexStopped(ScannerMutexReason),

    // --- APT decoder (#482) ---
    /// One decoded NOAA APT image line. Emitted from the DSP
    /// thread when the live FM-demodulated audio path's `AptDecoder`
    /// produces a new line. The UI handler routes it to the open
    /// `AptImageView` (no-op if the viewer isn't open).
    ///
    /// Cadence: ~2 lines/sec during a NOAA APT pass (the spec's
    /// fixed line rate). Boxed because `AptLine` is ~2 KB while
    /// every other variant is tiny — boxing keeps the enum's
    /// stack size in line with the rest, which matters for the
    /// `mpsc::Receiver::try_recv()` hot path that copies the
    /// returned `DspToUi` value once per drain.
    AptLine(Box<AptLine>),
    // --- SSTV decoder (#472 — ISS SSTV) ---
    /// VIS header detected — the decoder has identified the SSTV
    /// mode and a new image is starting. Emitted from the DSP
    /// thread when `sstv_decode_tap` receives a
    /// `slowrx::SstvEvent::VisDetected`.
    ///
    /// `mode_label` is the static, human-readable name of the
    /// detected mode (e.g. `"PD120"`, `"PD180"`, `"PD240"`).
    /// Strings are `&'static str` because the slowrx mode name
    /// list is bounded and stable; there's no allocation per VIS
    /// event. The UI surfaces this in the SSTV viewer's window
    /// title subtitle so the user can see which mode the active
    /// image is being decoded as.
    SstvVisDetected {
        /// Human-readable mode name (e.g. `"PD120"`).
        mode_label: &'static str,
        /// How the decoder found the image's start (and so how sure it
        /// is of the mode).
        start: SstvImageStart,
    },
    /// One decoded SSTV scan line. Emitted from the DSP thread when
    /// `sstv_decode_tap` receives a `slowrx::SstvEvent::LineDecoded`.
    /// The UI handler uses this as a redraw trigger for the live
    /// viewer — the actual pixels are written into the shared
    /// `SstvImageHandle` before this message is sent, so the viewer
    /// only needs the index to know a new row is ready.
    ///
    /// `line_index` is 0-based. Cadence depends on the SSTV mode:
    /// PD120 produces 248 line pairs (496 rows) over ~120 s;
    /// PD180 over ~180 s; PD240 over ~240 s (all 640 × 496).
    /// ISS ARISS events typically send ~12 images per active pass
    /// window.
    SstvLineDecoded(u32),
    /// One complete SSTV image. Emitted from the DSP thread when
    /// `sstv_decode_tap` receives a `slowrx::SstvEvent::ImageComplete`.
    /// The viewer can recover any missed rows from the latest completion.
    /// The pass-save queue keeps every image for PNG export at LOS.
    SstvImageComplete(sdr_radio::sstv_image::CompletedSstvImage),
    /// One decoded ACARS frame. Boxed because `AcarsMessage`
    /// holds an inline `String` body and `arrayvec` fields,
    /// so the enum's stack footprint stays small.
    AcarsMessage(Box<sdr_acars::AcarsMessage>),
    /// Per-channel ACARS stats. Emitted no more than once per
    /// `ACARS_STATS_EMIT_INTERVAL_MS` while ACARS is on.
    AcarsChannelStats(Box<[sdr_acars::ChannelStats]>),
    /// Ack for `UiToDsp::SetAcarsEnabled`. `Ok(true)` after a
    /// successful engage; `Ok(false)` after disengage; `Err`
    /// on any failure (bank init, source retune, etc).
    AcarsEnabledChanged(Result<bool, crate::acars_airband_lock::AcarsEnableError>),
    /// Surfaces an output writer's open / DNS / I/O error to
    /// the UI for toast display. Sent on `JsonlWriter::open`
    /// or `UdpFeeder::open` failure. Issue #578.
    AcarsOutputError {
        /// `"jsonl"` or `"udp"` — used to scope the toast.
        kind: &'static str,
        /// Human-readable error message (already includes
        /// the file path or host:port).
        message: String,
    },
    /// One decoded Orbcomm event (a parsed packet or a completed
    /// multi-fragment message) from `orbcomm_decode_tap`. Boxed
    /// for the same reason `AcarsMessage` is — keeps the enum's
    /// stack footprint small. Issue #865.
    OrbcommEvent(Box<sdr_orbcomm::OrbcommEvent>),
    /// Per-channel Orbcomm stats. Emitted no more than once per
    /// second while the tap is enabled. Boxed as a slice —
    /// `ORBCOMM_CHANNELS_HZ` is a fixed 9-channel list, but the
    /// slice keeps the same variable-width convention as
    /// `AcarsChannelStats`. Issue #865.
    OrbcommChannelStats(Box<[sdr_orbcomm::ChannelStats]>),
    /// Ack for `UiToDsp::SetOrbcommEnabled`, carrying the state the
    /// engine actually settled on — which is not always the state
    /// the UI asked for. An enable is refused synchronously in these
    /// cases, and each acks `false` after a `DspToUi::Error`
    /// explaining why:
    ///
    /// - a satellite pass has not yet returned the receiver;
    /// - the scanner, a cluster scan or Range Search is running
    ///   (they and Orbcomm are mutually exclusive);
    /// - ACARS is on (it forces the decimation too);
    /// - forcing frontend decimation to 1 failed (`engage_orbcomm`
    ///   rolls the ratio back before acking).
    ///
    /// Unlike `AcarsEnabledChanged` this is a plain `bool` rather
    /// than a `Result`: the refusal reason is already a user-facing
    /// `DspToUi::Error`, and the UI switch only needs the settled
    /// state to follow. A *bank-init* failure is a later
    /// failure mode that this ack never carries at all — it happens
    /// on the first block after engage and surfaces through the
    /// tap's own one-shot `DspToUi::Error` latch (mirrors the LRPT
    /// pattern). Issue #865.
    OrbcommEnabledChanged(bool),

    // --- WEFAX decoder (#877) ---
    /// One decoded WEFAX scan line. Emitted from the DSP thread
    /// when `wefax_decode_tap` receives a new line from
    /// `WefaxDecoder`. The UI handler uses this as a redraw
    /// trigger for the live chart viewer — the actual pixels are
    /// written into the shared `WefaxImageHandle` before this
    /// message is sent, so the viewer only needs the index to
    /// know a new row is ready. Mirrors `SstvLineDecoded`.
    ///
    /// `line_index` is 0-based. WEFAX has no fixed total-line-count
    /// header (unlike SSTV modes); the image grows on demand.
    WefaxLineDecoded(u32),
    /// One complete WEFAX chart. Emitted from the DSP thread when a
    /// chart ends — on the stop tone, the next chart's phasing
    /// preamble, or a sustained loss of fax presence — or when an
    /// unending chart reaches the image-height cap and is saved in
    /// parts (#921). The chart keeps quit protection active while this
    /// event is queued, until the UI dispatches its save.
    WefaxImageComplete(sdr_radio::wefax_image::CompletedWefaxImage),
    /// Decoder phase transition (Idle / Phasing / Imaging /
    /// Stopped). UI surfaces this as a status label in the live
    /// chart viewer.
    WefaxState(WefaxState),
    /// Edge-triggered fax-subcarrier presence on the tuned WEFAX channel.
    WefaxPresence(bool),
}

impl DspToUi {
    /// The name of the variant, for the log: what an event holds, such as the
    /// name of a channel, stays out of there.
    #[must_use]
    pub fn kind(&self) -> String {
        let mut text = format!("{self:?}");
        let end = text.find(|c: char| !c.is_alphanumeric());
        text.truncate(end.unwrap_or(text.len()));
        text
    }
}

/// AGC type for the source panel's three-way selector. Users pick
/// between the tuner's hardware AGC (overshoots on strong signals,
/// see #332), the pure-DSP software AGC on the IQ stream (well-
/// behaved, see #354), or Off (manual gain). Fresh installs
/// default to `Software` — hardware AGC is the documented-problem
/// path, so new users get the well-behaved option out of the box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgcType {
    /// No AGC — manual gain is the user's sole control.
    Off,
    /// Hardware AGC uses the RTL tuner, or the Airspy LNA and mixer.
    Hardware,
    /// Pure-DSP envelope follower on IQ inside `IfChain`.
    Software,
}

impl AgcType {
    /// Default AGC type for fresh installs. Software-first rule
    /// described on the enum docstring — hardware AGC is the
    /// documented-problem path, software is the smooth default.
    pub const DEFAULT: Self = Self::Software;
}

/// Airspy stores an integer linearity step even in automatic mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AirspyGain {
    pub step: u8,
    pub agc: AgcType,
}

impl Default for AirspyGain {
    fn default() -> Self {
        Self {
            step: sdr_source_airspy::FIRST_TIME_LINEARITY_STEP,
            agc: AgcType::DEFAULT,
        }
    }
}

/// Apply one control to the last accepted profile. A failed mode change
/// must not be retried by a later, independent edit to the step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GainEdit {
    Step(u8),
    Agc(AgcType),
    /// Recall the step and mode from one Airspy bookmark together.
    Profile(AirspyGain),
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct GainEditId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GainOutcome {
    Accepted,
    Rejected,
    /// Both the requested write and rollback failed. RX has stopped.
    ReopenRequired,
}

/// Correlates a firmware table with the selection that opened the source.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SourceSelectionId(pub u64);

/// Correlates a rate setter reply with the user edit that requested it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RateEditId(pub u64);

/// Available source types for IQ input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceType {
    /// RTL-SDR USB dongle.
    RtlSdr,
    /// Raw TCP/UDP network IQ stream (generic, fixed-format).
    Network,
    /// WAV file playback.
    File,
    /// rtl_tcp-protocol network source — speaks the RTL0 handshake,
    /// supports discovery via mDNS, and tunes the remote dongle via
    /// the 5-byte command channel. Distinct from `Network` because
    /// the wire protocol and feature set diverge.
    RtlTcp,
    /// Airspy R2 / Mini USB receiver (`libairspy-rs`). 12-bit ADC,
    /// firmware-reported rate table, composite linearity gain. Per
    /// issue #848.
    Airspy,
}

/// Invalid persisted data must never be treated as an explicit wildcard.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum AirspyUnit {
    #[default]
    FirstAvailable,
    /// The unit with this serial. The driver treats zero as a wildcard on
    /// some open paths, so the type cannot hold it.
    Serial(std::num::NonZeroU64),
    Invalid,
}

/// Receivers authorized for automatic antenna power.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BiasPreferences {
    pub airspy: std::collections::BTreeSet<std::num::NonZeroU64>,
    pub rtl: std::collections::BTreeSet<String>,
}

impl BiasPreferences {
    /// Revocation follows the displayed serial even if Stop or a switch
    /// made the original hardware command stale.
    pub fn revoke(&mut self, receiver: &BiasTeeStatus) -> bool {
        match receiver.source {
            SourceType::Airspy => {
                matches!(receiver.unit, AirspyUnit::Serial(sn) if self.airspy.remove(&sn))
            }
            SourceType::RtlSdr => receiver
                .rtl_serial
                .as_ref()
                .is_some_and(|sn| self.rtl.remove(sn)),
            _ => false,
        }
    }
}

/// The UI may already have stopped draining events when cleanup runs.
#[derive(Debug, Default)]
pub struct ShutdownReport {
    /// Last accepted Airspy preference, even if GTK missed the reply.
    pub airspy_rate_hz: Option<f64>,
    /// A completed edit can still be waiting for GTK at quit.
    pub airspy_gain: Option<AirspyGain>,
    pub preferences: BiasPreferences,
    pub release_failures: std::collections::BTreeSet<String>,
}

/// Only the session that produced this status may accept a hardware toggle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BiasTeeStatus {
    pub generation: u64,
    pub source: SourceType,
    pub unit: AirspyUnit,
    pub rtl_serial: Option<String>,
    pub live: bool,
    /// None means a write failed and the hardware state is unknown.
    pub enabled: Option<bool>,
}

/// Messages sent from the UI thread to the DSP pipeline thread.
#[derive(Debug)]
pub enum UiToDsp {
    /// Read-only snapshot for off-thread planning. No tune or scanner transition.
    InspectRange(std::sync::mpsc::SyncSender<Result<RangeReceiver, RangePreflightError>>),
    /// One immutable, local NFM range. Use a new subscription on restart.
    StartRangeSearch(Box<RangeRequest>),
    /// A stale session or retired target cannot change the current search.
    RangeSearch(sdr_scanner::range::sweep::Command),
    /// Start the DSP pipeline.
    Start,
    /// Stop the DSP pipeline.
    Stop,
    /// Terminal command. Acknowledge after cleanup and all earlier edits.
    Shutdown(std::sync::mpsc::Sender<ShutdownReport>),
    /// Tune to a new center frequency. The ID distinguishes retries at the same Hz.
    Tune {
        id: u64,
        freq_hz: f64,
    },
    /// Retune for one WEFAX dwell without queueing a disconnected tune.
    TryWefaxTune {
        id: u64,
        freq_hz: u64,
    },
    /// Transfer a running WEFAX receiver only if the source accepts the
    /// satellite frequency. The UI waits for `SatelliteTuneResult`.
    TrySatelliteTune(f64),
    /// Return a borrowed WEFAX receiver. A failed restore stops playback
    /// and reports `SourceStopped` in place of `SatelliteTuneRestored`.
    RestoreSatelliteTune(f64),
    /// Change the demodulation mode.
    SetDemodMode(DemodMode),
    /// Set the radio channel bandwidth (Hz).
    SetBandwidth(f64),
    /// Set the squelch threshold (dB).
    SetSquelch(f32),
    /// Enable or disable the squelch gate.
    SetSquelchEnabled(bool),
    /// Enable or disable auto-squelch, which learns how quiet the channel is.
    SetAutoSquelch(bool),
    /// Set the audio output volume (0.0..=1.0).
    SetVolume(f32),
    /// Set the FM deemphasis mode.
    SetDeemphasis(DeemphasisMode),
    /// Seed both preferences before the first source selection.
    RestoreSampleRates {
        rtl_hz: f64,
        airspy_hz: u32,
    },
    /// Change the source sample rate (Hz). IDs distinguish repeated edits.
    SetSampleRate {
        id: RateEditId,
        rate_hz: f64,
    },
    /// Set the decimation ratio (power-of-2, 1 = none).
    SetDecimation(u32),
    /// Enable or disable DC blocking.
    SetDcBlocking(bool),
    /// Enable or disable IQ inversion (conjugation) of the received signal
    /// and of the spectrum. An IQ recording keeps the samples as received.
    /// Answered by [`DspToUi::IqInversionApplied`].
    SetIqInversion(bool),
    /// Change the FFT size for spectrum display.
    SetFftSize(usize),
    /// Enable or disable the noise blanker.
    SetNbEnabled(bool),
    /// Enable or disable FM IF noise reduction.
    SetFmIfNrEnabled(bool),
    /// Seed both tuner families before the first open.
    RestoreTunerGains {
        rtl_db: f64,
        rtl_agc: AgcType,
        airspy: AirspyGain,
    },
    SetAirspyGain {
        id: GainEditId,
        edit: GainEdit,
    },
    /// Set RTL gain in dB or an Airspy integer step. GTK uses `SetAirspyGain` for acknowledgement.
    SetGain(f64),
    /// Enable or disable hardware AGC independently of software AGC.
    /// The GTK selector offers one mode at a time. Headless callers can
    /// combine tuner AGC and software processing of the IQ stream.
    SetAgc(bool),
    /// Enable or disable the **software** IF AGC — a pure-DSP
    /// envelope follower on the IQ stream inside `IfChain`. Well-
    /// behaved alternative to the tuner's hardware AGC for the
    /// strong-signal distortion case documented in #332 / #354.
    SetSoftwareAgc(bool),
    /// Enable or disable IQ correction.
    SetIqCorrection(bool),
    /// Set the FFT window function.
    SetWindowFunction(sdr_pipeline::iq_frontend::FftWindow),
    /// Set the VFO frequency offset from center in Hz (for click-to-tune).
    SetVfoOffset(f64),
    /// Set the noise blanker level (threshold multiplier, >= 1.0).
    SetNbLevel(f32),
    /// Enable or disable WFM stereo decode.
    SetWfmStereo(bool),
    /// Set the FFT display frame rate (FPS).
    SetFftRate(f64),
    /// Master FFT compute gate. When `false`, the IQ frontend skips
    /// the entire FFT accumulation + compute loop — saving the
    /// per-sample copy into the FFT accumulator, the windowing
    /// pass, and the FFT itself. Audio / demod / decimation /
    /// recording paths continue to run normally; only the spectrum-
    /// display path is suspended.
    ///
    /// Used by the UI to pause the waterfall when the user toggles
    /// it off via the Display sidebar (#646) or the window is
    /// minimized (#647). Independent of `SetFftRate` — the rate is
    /// preserved across enable / disable cycles so re-enabling
    /// resumes at the previously-configured frame rate without a
    /// settings round-trip.
    SetFftEnabled(bool),
    /// Enable or disable the audio high-pass filter (voice modes).
    SetHighPass(bool),
    /// Enable or disable the audio notch filter.
    SetNotchEnabled(bool),
    /// Set the audio notch filter frequency in Hz.
    SetNotchFrequency(f32),
    /// Set the CTCSS sub-audible tone squelch mode.
    SetCtcssMode(CtcssMode),
    /// Set the CTCSS detection threshold (normalized magnitude, `(0, 1]`).
    SetCtcssThreshold(f32),
    /// Set the voice-activity squelch mode (Off / Syllabic / Snr).
    SetVoiceSquelchMode(VoiceSquelchMode),
    /// Set the voice-squelch threshold for the currently active
    /// mode. Unit depends on the mode: normalized envelope ratio
    /// for Syllabic, dB for Snr. No-op when mode is Off.
    SetVoiceSquelchThreshold(f32),
    /// Set the audio output device by `PipeWire` node name.
    SetAudioDevice(String),
    /// Switch the audio sink type (local audio device vs network
    /// stream). The controller stops the current sink, swaps to
    /// the new variant using the persisted device/network config,
    /// and restarts it if the engine is currently running. Per
    /// issue #247.
    SetAudioSinkType(AudioSinkType),
    /// Configure the network audio sink hostname, port, and
    /// protocol. The controller stores the config on `DspState`
    /// so a future switch to `AudioSinkType::Network` (or a
    /// rebuild of an already-active network sink) picks the new
    /// values up. If the network sink is currently active, the
    /// controller also rebuilds it inline so the new endpoint
    /// takes effect immediately. Per issue #247.
    SetNetworkSinkConfig {
        hostname: String,
        port: u16,
        protocol: Protocol,
    },
    /// Switch the source type (stops current source if running).
    SetSourceType {
        id: SourceSelectionId,
        source_type: SourceType,
    },
    /// Configure network source hostname, port, and protocol.
    SetNetworkConfig {
        hostname: String,
        port: u16,
        protocol: sdr_types::Protocol,
    },
    /// Configure `rtl_tcp` client role + auth key. Takes effect
    /// on the NEXT connect (already-open sessions keep their
    /// admitted role until they disconnect). `requested_role`
    /// drives the `ClientHello.role` byte; `auth_key` activates
    /// the eager-auth path (#394) when `Some`. Both fields are
    /// independent — a caller can change just the role
    /// (Control ↔ Listen) or just rotate the key. Per issue
    /// #396.
    SetRtlTcpClientConfig {
        /// Role to request in the next connect. `Role::Control`
        /// is the default / back-compat path; `Role::Listen`
        /// opts into the #392 concurrent-listener flow.
        requested_role: sdr_server_rtltcp::extension::Role,
        /// Pre-shared key (#394) to send eagerly with the hello.
        /// `None` disables the auth gate (no key on the wire);
        /// `Some(bytes)` sets `FLAG_HAS_AUTH` and emits an
        /// `AuthKeyMessage` follow-up.
        auth_key: Option<Vec<u8>>,
    },
    /// Set the file path for file source playback.
    SetFilePath(std::path::PathBuf),
    /// Toggle loop-on-EOF for the file playback source. `true`
    /// rewinds to the start of the file on EOF and keeps
    /// streaming; `false` stops the source at EOF. No-op when
    /// the active source isn't `.file`. Per issue #236.
    SetFileLooping(bool),
    /// Set PPM frequency correction for RTL-SDR crystal offset.
    SetPpmCorrection(i32),
    // ------------------------------------------------------
    //  rtl_tcp-specific commands (#325)
    //
    //  These dispatch to the active `Source` via the new hook
    //  methods on `sdr_pipeline::source_manager::Source`. Non-
    //  rtl_tcp sources no-op; the rtl_tcp client forwards each
    //  to the matching wire command. Generic tuning commands
    //  (tune / set_gain / set_ppm_correction / etc.) still flow
    //  through `Source::set_*` — these cover only the knobs the
    //  rtl_tcp wire protocol exposes that aren't on the generic
    //  source surface.
    // ------------------------------------------------------
    /// Restore intent without writing to an idle or unrelated device.
    RestoreBiasPreferences(BiasPreferences),
    /// A live toggle must refer to the same receiver even across a restart.
    SetBiasTee {
        receiver: BiasTeeStatus,
        enabled: bool,
    },
    /// Select the receiver for the next Airspy open.
    SetAirspyUnit(AirspyUnit),
    /// Enumerate connected Airspy devices. The answer is a
    /// [`DspToUi::AirspyDeviceList`] from a scan thread, so it can arrive
    /// after the answers to later commands. A request during a running
    /// scan starts no second thread: that thread answers, scans once more
    /// and answers again, so the last answer is of a scan that started
    /// after the request. Per #848 phase 5.
    RefreshAirspyDevices,
    /// Set the upconverter offset in Hz (0 = none). Hardware tunes to
    /// `display frequency + offset`; every other layer stays in
    /// display frequencies. Per issue #848 phase 4 (`SpyVerter`
    /// +120 MHz, Ham-It-Up +125 MHz).
    SetConverterOffset(f64),
    /// Set direct-sampling mode (0 = off, 1 = I branch, 2 = Q
    /// branch). Engine rejects values outside that range.
    SetDirectSampling(i32),
    /// Enable or disable tuner offset-tuning mode.
    SetOffsetTuning(bool),
    /// Enable or disable RTL2832 digital AGC. Distinct from
    /// the tuner (analog) AGC that `SetAgc` controls.
    SetRtlAgc(bool),
    /// Set tuner gain by index into the tuner's discrete gain
    /// table. Index is bounds-checked against `Source::gains()`
    /// at dispatch time.
    SetGainByIndex(u32),
    /// Start recording demodulated audio to a WAV file.
    StartAudioRecording(std::path::PathBuf),
    /// Start the deferred WAV recording only if the accepted WEFAX
    /// handoff is still live when the command reaches the DSP.
    StartSatelliteAudioRecording(std::path::PathBuf),
    /// Stop audio recording and finalize the WAV file.
    StopAudioRecording,
    /// Start recording raw IQ samples to a WAV file.
    StartIqRecording(std::path::PathBuf),
    /// Stop IQ recording and finalize the WAV file.
    StopIqRecording,
    /// Hand the DSP thread a clone of the shared
    /// `sdr_radio::lrpt_image::LrptImage` handle the live LRPT
    /// viewer reads from. Sent by the wiring layer at AOS for
    /// LRPT auto-record passes (or whenever the user opens the
    /// LRPT viewer manually). The DSP thread stores the handle
    /// and pushes decoded scan lines into it whenever the LRPT
    /// decoder tap runs (`current_mode` == `DemodMode::Lrpt`).
    /// Per epic #469 task 7.
    SetLrptImage(sdr_radio::lrpt_image::LrptImage),
    /// Drop the shared LRPT image handle. Sent at LOS / when
    /// the live viewer closes — stops the LRPT decoder from
    /// pushing further lines (next AOS will re-set with a fresh
    /// handle). Decoder state itself stays alive until the
    /// next source-stop, mirroring the APT decoder's
    /// "decoder kept across mode toggles" behavior.
    ClearLrptImage,
    /// Start scheduled LRPT reception on the DSP thread.
    /// Sent at AOS right after `SetLrptDownlink` so
    /// the two are processed in queue order: a profile change
    /// flushes the old decoder's held-back row group into the
    /// image first, then the canvas is wiped for the new pass.
    /// Clearing from the UI thread directly raced that flush and
    /// could leave the previous pass's tail on the fresh canvas
    /// (CR on PR #806). The handle is passed explicitly so the
    /// clear works whether or not the DSP currently holds it.
    BeginLrptPass {
        image: sdr_radio::lrpt_image::LrptImage,
        /// A WEFAX transfer requires a still-valid tune. A direct
        /// recording can start while the receiver is idle.
        from_wefax: bool,
    },
    /// Release the held-back group and detach the pass before the
    /// following decoder reset. The UI never waits on this operation.
    FinalizeLrptPass,
    /// Tell the DSP thread which Meteor LRPT downlink profile
    /// (modulation + differential precoding) to use for the next
    /// decoder init. Sent by the wiring layer at AOS from
    /// the `KnownSatellite::lrpt_modulation` / `lrpt_differential`
    /// catalog fields. Drops any existing LRPT decoder so the next
    /// IQ chunk re-inits with the new profile; safe to send
    /// mid-pass. Per #662 / #730.
    SetLrptDownlink(sdr_radio::lrpt_decoder::LrptDownlink),
    /// Hand the DSP thread a clone of the shared
    /// `sdr_radio::sstv_image::SstvImageHandle` the live SSTV
    /// viewer reads from. Sent by the wiring layer at AOS for
    /// SSTV auto-record passes (or whenever the user opens the
    /// SSTV viewer manually). The DSP thread stores the handle
    /// and writes decoded scan lines into it whenever the SSTV
    /// decoder tap runs (`current_mode` == `DemodMode::Nfm`).
    /// Per epic #472.
    SetSstvImage(sdr_radio::sstv_image::SstvImageHandle),
    /// Drop the shared SSTV image handle. Sent at LOS / when
    /// the live viewer closes — the DSP decoder continues
    /// running (lines are silently discarded) until the next
    /// source-stop. Mirrors the LRPT `ClearLrptImage` pattern.
    /// Per epic #472.
    ClearSstvImage,
    /// Hand the DSP thread a clone of the shared
    /// `sdr_radio::wefax_image::WefaxImageHandle` the live WEFAX
    /// chart viewer reads from. Sent by the wiring layer whenever
    /// the user opens the WEFAX viewer (or a future auto-record
    /// flow arms it). The DSP thread stores the handle and writes
    /// decoded scan lines into it whenever the WEFAX decoder tap
    /// runs. Mirrors `SetSstvImage`. Issue #877.
    SetWefaxImage(sdr_radio::wefax_image::WefaxImageHandle),
    /// Drop the shared WEFAX image handle. Reserved for explicit
    /// teardown paths that must discard subsequent decoded lines.
    /// Closing the live viewer does not send this command because
    /// decoding and automatic chart saving continue in the background.
    /// Mirrors `ClearSstvImage`. Issue #877.
    ClearWefaxImage,
    /// Discard an interrupted chart and its presence history without
    /// disturbing the satellite decoders or detaching the viewer.
    ResetWefaxDecoder,
    /// Start sending audio to the transcription engine.
    EnableTranscription(std::sync::mpsc::SyncSender<sdr_transcription::TranscriptionInput>),
    /// Stop sending audio to the transcription engine.
    DisableTranscription,
    /// Enable a generic audio tap that receives 16 kHz mono f32
    /// samples downsampled from the post-demod 48 kHz stereo
    /// stream. Distinct from `EnableTranscription` which pushes
    /// 48 kHz interleaved stereo to the sdr-transcription backends;
    /// this path targets embedders that want a speech-recognizer-ready
    /// stream without pulling in the sdr-transcription dependency.
    EnableAudioTap(std::sync::mpsc::SyncSender<Vec<f32>>),
    /// Disable the audio tap enabled by `EnableAudioTap`. No-op when
    /// no tap is active.
    DisableAudioTap,
    /// Stop the `rtl_tcp` client connection without changing the
    /// selected source type. Sends `source.stop()` so the manager
    /// thread tears down and the connection state transitions to
    /// `Disconnected`. User can reconnect via the Play button or
    /// `RetryRtlTcpNow`.
    DisconnectRtlTcp,
    /// Force an immediate reconnect of the active `rtl_tcp` client
    /// by stopping and restarting the source. Useful when the
    /// server just came back online and the user doesn't want to
    /// wait for the current exponential-backoff delay to expire.
    /// No-op when the active source is not `RtlTcp`.
    RetryRtlTcpNow,
    /// One-shot "Take control" reconnect (#393 takeover handshake).
    /// Sets `FLAG_REQUEST_TAKEOVER` on the NEXT `ClientHello`
    /// and triggers an immediate reconnect; the bit auto-clears
    /// after that single attempt so subsequent reconnects (e.g.,
    /// transport-level retries) don't keep displacing whoever
    /// just got admitted. Surfaced by the UI when the user
    /// clicks "Take control" on the `ControllerBusy` toast. No-op
    /// when the active source is not `RtlTcp`. Per issue #396.
    RetryRtlTcpWithTakeover,
    // --- Scanner (#317) ---
    /// Master scanner on/off toggle.
    SetScannerEnabled(bool),
    /// Start with the current resolved bookmark list and confirmed receiver geometry.
    StartBookmarkCluster {
        source_id: SourceSelectionId,
        priority_interruption: bool,
    },
    /// Explicit engine-only session on the current local capture (#888).
    StartClusterWindow(Box<ClusterWindowRequest>),
    /// Plan and rotate over the complete snapshot. Supply the receiver's
    /// legal contiguous tuning range in display Hz after converter correction.
    /// The request center is the manual tune to restore at session end.
    StartClusterScan {
        request: Box<ClusterWindowRequest>,
        center_range_hz: std::ops::RangeInclusive<u64>,
    },
    /// Replace the scanner's channel list. UI projects bookmarks
    /// with `scan_enabled = true` into `ScannerChannel`s (folding
    /// defaults + overrides at projection time) and dispatches
    /// this on startup + any bookmark/default change.
    UpdateScannerChannels(Vec<sdr_scanner::ScannerChannel>),
    /// Session-scoped lockout — scanner skips this channel until
    /// unlocked or scanner is disabled.
    LockoutScannerChannel(sdr_scanner::ChannelKey),
    /// Clear a lockout. If scanner stalled into `Idle` via
    /// `EmptyRotation` (all channels locked) this resumes
    /// rotation automatically.
    UnlockScannerChannel(sdr_scanner::ChannelKey),
    /// Flush in-flight imaging-decoder state (APT + LRPT) without
    /// closing the source. The source-stop path (`cleanup`)
    /// already does this on full Stop, but the auto-record flow
    /// when `was_running == true` pre-AOS keeps the source open
    /// across pass boundaries — leaving the LRPT pipeline's
    /// `ImageAssembler` and the APT decoder's accumulator
    /// retaining state from pass N when pass N+1 begins. The
    /// auto-record state machine emits this at the
    /// `Recording → Finalizing` transition (LOS) so each pass
    /// starts with clean decoder state regardless of whether the
    /// source is power-cycled. Per issue #544.
    ResetImagingDecoders,
    /// Engage or release the ACARS airband lock. `true` snapshots
    /// the prior source config and forces the active region's center
    /// ([`crate::acars_airband_lock::AcarsRegion::center_hz`]), the
    /// source rate that [`crate::acars_airband_lock::lock_rate_hz`]
    /// picks for the receiver, and frontend decim=1; `false` restores
    /// the snapshot.
    SetAcarsEnabled(bool),
    /// Enable or disable the Orbcomm decode tap. While on, it
    /// holds the frontend decimation at 1 and refuses the commands
    /// that would change it (`SetDemodMode`, `SetSampleRate`,
    /// `SetDecimation`). Unlike ACARS, it does not force the source
    /// rate or center — it decodes whatever
    /// channels of `sdr_orbcomm::ORBCOMM_CHANNELS_HZ` fall inside
    /// the currently live source span. Engaging and releasing both clear
    /// the bank + init-failure latch + tracked geometry so the next
    /// tap call picks up the live geometry fresh. Issue #865.
    SetOrbcommEnabled(bool),
    /// Toggle the ACARS JSONL log writer on/off. Issue #578.
    SetAcarsJsonlEnabled(bool),
    /// Update the JSONL log path. Empty string ⇒ default
    /// path (`~/sdr-recordings/acars.jsonl`). Issue #578.
    SetAcarsJsonlPath(String),
    /// Toggle the ACARS UDP JSON feeder on/off. Issue #578.
    SetAcarsNetworkEnabled(bool),
    /// Update the feeder host:port. Issue #578.
    SetAcarsNetworkAddr(String),
    /// Switch the ACARS channel set / region (issue #581). The
    /// DSP records this on `state.acars.region`; the next
    /// `SetAcarsEnabled(true)` consults it to pick channels and
    /// the source center frequency. No-op while engaged (the
    /// airband lock rejects geometry mutations); the user
    /// disengages, switches region, then re-engages.
    SetAcarsRegion(crate::acars_airband_lock::AcarsRegion),
    /// Update the operator station ID embedded in the JSON's
    /// `station_id` field. Empty string ⇒ field omitted.
    /// Issue #578.
    SetAcarsStationId(String),
}

#[cfg(test)]
mod tests;
