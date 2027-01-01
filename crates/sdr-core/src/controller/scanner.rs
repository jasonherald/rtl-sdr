//! Scanner engine bridge — applies `sdr_scanner` command outputs to the
//! DSP state and reports the active channel to the UI.

use super::{
    DspState, DspToUi, RxVfo, ScannerMutexReason, auto_decimation_ratio, cluster, mpsc,
    stop_any_recording,
};

pub(super) mod quiet_levels;

/// Both scan modes: the sequential scanner, a Cluster session, and what they share.
pub(super) struct State {
    /// Scanner state machine. Fed sample ticks + squelch edges
    /// from the IQ loop + UI command events from `handle_command`.
    /// Emitted commands are applied inline via
    /// `apply_scanner_commands`.
    pub(super) scanner: sdr_scanner::Scanner,
    pub(super) cluster: Option<cluster::Session>,
    pub(super) last_range_session: Option<u64>,
    /// Cache of the last-pushed `ScannerChannel` list — read by
    /// `emit_scanner_active_channel` when building the
    /// `DspToUi::ScannerActiveChannelChanged` payload, since the
    /// scanner itself emits only the `ChannelKey` and the UI
    /// payload needs the full freq/demod/bandwidth/name tuple.
    pub(super) channels: Vec<sdr_scanner::ScannerChannel>,
    /// Scanner-driven audio mute flag. Set by
    /// `ScannerCommand::MuteAudio(true)` during Retuning /
    /// Dwelling / Hanging phases, cleared on Listening entry.
    /// When `true`, the audio-sink write path fills `bufs.audio`
    /// with silence in-place so the user hears nothing during
    /// retune / no-activity windows while the DSP chain still
    /// runs (squelch edges still fire → scanner state machine
    /// stays live).
    pub(super) muted: bool,
    /// Ignore carrier reports from the old tune until a hop succeeds.
    pub(super) retune_failed: bool,
    /// How loud the channels of the sequential scanner are when quiet.
    pub(super) levels: quiet_levels::Memory,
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
    pub(super) squelch: sdr_scanner::SquelchState,
}

impl State {
    /// The state of a new engine.
    pub(super) fn new() -> Self {
        Self {
            scanner: sdr_scanner::Scanner::new(),
            cluster: None,
            last_range_session: None,
            channels: Vec::new(),
            muted: false,
            retune_failed: false,
            levels: quiet_levels::Memory::default(),
            squelch: sdr_scanner::SquelchState::Closed,
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum HopFailure {
    #[error("Scanner hop rejected")]
    Rejected,
    #[error("Scanner lost the receiver's tune or its stream")]
    LostTune,
    /// The user has to be told what this means for antenna power too.
    #[error(transparent)]
    Unplugged(sdr_types::SourceError),
}

fn calibrating(state: &DspState) -> bool {
    let gate = state.radio.if_chain();
    gate.auto_squelch_enabled() && !gate.squelch_ready()
}

/// Auto-squelch passes all 50 calibration blocks, even silence. At
/// 250 kS/s a full 16,384-pair read lasts 65.5 ms, so the first real
/// carrier decision would take over three seconds on every visit.
/// Fit calibration into one second of IQ, then resume full reads.
pub(super) fn iq_read_len(state: &DspState) -> usize {
    let full = state.bufs.iq.len();
    if state.scan.scanner.is_enabled() && !state.scan.retune_failed && calibrating(state) {
        let blocks = f64::from(sdr_dsp::noise::NOISE_FLOOR_SETTLE_BLOCKS);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let limit = (state.sample_rate / blocks) as usize;
        full.min(limit.max(1))
    } else {
        full
    }
}

/// Apply scanner-emitted commands to the DSP state.
pub(super) fn apply_scanner_commands(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    commands: Vec<sdr_scanner::ScannerCommand>,
) {
    for cmd in commands {
        match cmd {
            sdr_scanner::ScannerCommand::Retune {
                freq_hz,
                demod_mode,
                bandwidth,
                ctcss,
                voice_squelch,
            } => {
                match handle_scanner_retune(
                    state,
                    dsp_tx,
                    freq_hz,
                    demod_mode,
                    bandwidth,
                    ctcss,
                    voice_squelch,
                ) {
                    Ok(()) => state.scan.retune_failed = false,
                    Err(HopFailure::Rejected) => state.scan.retune_failed = true,
                    // Discard the rest of this hop's state and UI events.
                    Err(HopFailure::LostTune) => return end_scan(state, dsp_tx),
                    Err(HopFailure::Unplugged(error)) => {
                        super::bias::report_if_lost(state, dsp_tx, &error);
                        let _ = dsp_tx.send(DspToUi::ScannerTuneLost(None));
                        return end_scan(state, dsp_tx);
                    }
                }
            }
            sdr_scanner::ScannerCommand::MuteAudio(muted) => {
                state.scan.muted = muted;
            }
            sdr_scanner::ScannerCommand::ActiveChannelChanged(key) => {
                report_hop(state, dsp_tx, key);
            }
            sdr_scanner::ScannerCommand::StateChanged(scanner_state) => {
                let _ = dsp_tx.send(DspToUi::ScannerStateChanged(scanner_state));
            }
            sdr_scanner::ScannerCommand::EmptyRotation => {
                let _ = dsp_tx.send(DspToUi::ScannerEmptyRotation);
            }
        }
    }
}

/// Stop the scan and the source after a hop that left no usable stream.
fn end_scan(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    handle_set_scanner_enabled(state, dsp_tx, false);
    super::stop_source(state, dsp_tx);
}

fn report_hop(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    key: Option<sdr_scanner::ChannelKey>,
) {
    // Retune and the accompanying channel notification are
    // issued in one batch. A failed hop must not advertise
    // the requested mode's bandwidth lock to GTK.
    match key {
        Some(key) if state.scan.retune_failed => {
            let _ = dsp_tx.send(DspToUi::ScannerRetuneFailed(key));
        }
        key => {
            state.scan.retune_failed = false;
            let ended = key.is_none();
            if ended {
                // Every end of a scan comes through here: switched off, no
                // channel left, a lost tune, a recording that takes over.
                state.radio.clear_voice_squelch_override();
                quiet_levels::leave(state);
            }
            emit_scanner_active_channel(state, dsp_tx, key);
            if ended {
                super::radio::republish_voice_gate(state, dsp_tx);
            }
        }
    }
}

/// Shown when an Airspy answers a hop that it is not running. The error's
/// own words, "not running", name neither the receiver nor a way out.
const AIRSPY_ENDED_TEXT: &str =
    "Scanner stopped. Airspy reception has ended. Press Play to start it again.";

/// The receiver of a hop: which of its two tunes the hop calls, and which
/// of its answers end the scan.
#[derive(Clone, Copy)]
struct HopReceiver {
    source_type: super::SourceType,
    running: bool,
}

impl HopReceiver {
    fn of(state: &DspState) -> Self {
        Self {
            source_type: state.source_type,
            running: state.running,
        }
    }

    /// A failed local RTL-SDR write can invalidate the old tune, so a
    /// running one takes the tune that recovers it, as a live satellite
    /// handoff does. The other sources keep their deferred and pre-start
    /// tuning.
    fn tunes_live(self) -> bool {
        self.running && self.source_type == super::SourceType::RtlSdr
    }

    /// What to tell the user when `error` ends the scan, or `None` for a
    /// refusal that costs this channel only.
    ///
    /// A restore that failed leaves any receiver on an unknown tune. An
    /// Airspy that is not running has no stream left: the next read
    /// would stop the source, say only "not running" and leave the
    /// scanner switched on. A manual tune stops the source for both.
    fn lost_text(self, error: &sdr_types::SourceError) -> Option<String> {
        use sdr_types::SourceError::{NotRunning, TuneRestoreFailed};
        match error {
            // The error names the failed change in lower case, as errors do.
            TuneRestoreFailed { .. } => Some(format!(
                "Scanner stopped. {}",
                super::source::sentence(error)
            )),
            NotRunning if super::source::airspy_stream_lost(self.source_type, error) => {
                Some(AIRSPY_ENDED_TEXT.into())
            }
            _ => None,
        }
    }
}

fn tune_scanner_source(
    source: Option<&mut (dyn super::Source + 'static)>,
    receiver: HopReceiver,
    dsp_tx: &mpsc::Sender<DspToUi>,
    freq_f64: f64,
) -> Result<(), HopFailure> {
    if let Some(source) = source {
        let result = if receiver.tunes_live() {
            source.tune_now(freq_f64)
        } else {
            source.tune(freq_f64)
        };
        if let Err(error) = result {
            tracing::warn!(?error, "scanner retune failed");
            if matches!(error, sdr_types::SourceError::Disconnected { .. }) {
                return Err(HopFailure::Unplugged(error));
            }
            let Some(text) = receiver.lost_text(&error) else {
                return Err(HopFailure::Rejected);
            };
            let _ = dsp_tx.send(DspToUi::ScannerTuneLost(Some(text)));
            return Err(HopFailure::LostTune);
        }
    }
    Ok(())
}

/// Apply one scanner `Retune` hop: center frequency, demod mode +
/// VFO rebuild, bandwidth, CTCSS, and voice squelch — mirroring the
/// manual `Tune` / `SetDemodMode` / `SetBandwidth` handlers so hops
/// leave the same persisted state behind. Split out of
/// [`apply_scanner_commands`] per CR on PR #841.
fn handle_scanner_retune(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    freq_hz: u64,
    demod_mode: sdr_types::DemodMode,
    bandwidth: f64,
    ctcss: Option<sdr_radio::af_chain::CtcssMode>,
    voice_squelch: Option<sdr_dsp::voice_squelch::VoiceSquelchMode>,
) -> Result<(), HopFailure> {
    // The scanner reports the whole channel in one event. Only reset
    // the old offset and publish the new tune after both DSP setup and
    // the hardware tune have succeeded (#1018).
    #[allow(clippy::cast_precision_loss)]
    let freq = freq_hz as f64;
    quiet_levels::leave(state);
    tune_scanner_channel(state, dsp_tx, freq, demod_mode, bandwidth)?;
    if super::source::commit_center_tune(state, freq) {
        let _ = dsp_tx.send(DspToUi::VfoOffsetAdjusted(0.0));
    }
    quiet_levels::land(state, freq_hz);

    // CTCSS is per-channel: force-Off when the new
    // channel doesn't carry a tone, otherwise a stale
    // tone gate would silence the new channel.
    let ctcss_mode = ctcss.unwrap_or(sdr_radio::af_chain::CtcssMode::Off);
    if let Err(e) = state.radio.set_ctcss_mode(ctcss_mode) {
        tracing::warn!(?e, "scanner retune: set_ctcss_mode failed");
    }
    // Voice squelch is device-level. A channel with its own overrides the
    // user's setting for this visit, and one without puts it back in force.
    if let Err(e) = state.radio.set_voice_squelch_override(voice_squelch) {
        tracing::warn!(?e, "scanner retune: set_voice_squelch_override failed");
    }
    // An inherited voice setting keeps its mode and threshold, but the
    // new bookmark must not inherit the old detector's 500 ms hold.
    state.radio.af_chain_mut().reset_squelch_history();
    Ok(())
}

fn reject_setup(error: impl std::fmt::Display) -> HopFailure {
    tracing::warn!(%error, "scanner channel setup failed");
    HopFailure::Rejected
}

/// Prepare the filters before touching hardware. A source rejection
/// drops the prepared changes and leaves the live signal path intact.
fn tune_scanner_channel(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    freq: f64,
    mode: sdr_types::DemodMode,
    requested: f64,
) -> Result<(), HopFailure> {
    let receiver = HopReceiver::of(state);
    let source = state.source.as_deref_mut();
    let bandwidth;
    if state.radio.current_mode() == mode {
        bandwidth = super::radio::bandwidth_for_mode(state.radio.demod_config(), requested);
        let filter = state
            .channel
            .vfo
            .as_mut()
            .map(|vfo| vfo.prepare_bandwidth(bandwidth))
            .transpose()
            .map_err(reject_setup)?;
        tune_scanner_source(source, receiver, dsp_tx, freq)?;
        if let Some(apply) = filter {
            apply();
        }
    } else {
        let (config, apply_mode) = state.radio.prepare_vfo_mode(mode).map_err(reject_setup)?;
        bandwidth = super::radio::bandwidth_for_mode(&config, requested);
        let if_rate = config.if_sample_rate;
        let ratio = auto_decimation_ratio(state.sample_rate, if_rate);
        let rate = state.frontend.sample_rate() / f64::from(ratio);
        let vfo = RxVfo::new(rate, if_rate, bandwidth, 0.0).map_err(reject_setup)?;
        let decimation = (ratio != state.frontend.decim_ratio())
            .then(|| state.frontend.prepare_decimation(ratio))
            .transpose()
            .map_err(reject_setup)?;

        tune_scanner_source(source, receiver, dsp_tx, freq)?;
        if let Some(apply) = decimation {
            apply();
            // The frontend's rate from here on, which the status bar
            // shows. The span is the source's rate, and a hop leaves that
            // alone (#1064).
            let _ = dsp_tx.send(DspToUi::SampleRateChanged(rate));
        }
        apply_mode();
        state.channel.vfo = Some(vfo);
        // Audio taps cannot span demodulators or reuse the prior phase.
        state.audio_tap.tx = None;
        state.audio_tap.phase = 0;
    }
    state.channel.bandwidth = bandwidth;
    state.radio.set_bandwidth(bandwidth);
    Ok(())
}

/// Build the `ScannerActiveChannelChanged` payload by looking
/// up the full channel info for the given key in the cached
/// channel list.
///
/// If `key` is `Some(k)` but `k` isn't in `scan.channels`
/// (a race between `UpdateScannerChannels` and
/// `ActiveChannelChanged`), we degrade to the idle-shape payload
/// (`key = None`, zeroed fields) rather than sending a non-None
/// key with zeroed freq/bandwidth/name — the UI can't tell
/// those apart from a valid zero-frequency channel, and the
/// resulting display would be incoherent (key says "active
/// channel X" but fields say "no channel"). A warning log
/// surfaces the cache miss so this stays diagnosable if it ever
/// fires in practice.
#[allow(
    clippy::needless_pass_by_value,
    reason = "owned key is passed from ScannerCommand::ActiveChannelChanged \
              and this helper decides whether it lands in the outgoing DspToUi \
              payload (cache hit) or gets logged + dropped (cache miss); \
              taking a reference would force callers to clone unnecessarily \
              on the common-case hit path"
)]
pub(super) fn emit_scanner_active_channel(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    key: Option<sdr_scanner::ChannelKey>,
) {
    let channel = key
        .as_ref()
        .and_then(|k| state.scan.channels.iter().find(|c| c.key == *k).cloned());
    if key.is_some() && channel.is_none() {
        tracing::warn!(
            ?key,
            "scanner active-channel key not found in cached ScannerChannels — \
             degrading to idle payload; likely an UpdateScannerChannels race"
        );
    }
    super::transcription::set_owner(state, channel.as_ref().map(|c| &c.key));
    let msg = match channel {
        Some(c) => DspToUi::ScannerActiveChannelChanged {
            freq_hz: c.key.frequency_hz,
            demod_mode: c.demod_mode,
            bandwidth: if c.demod_mode == state.radio.current_mode() {
                super::radio::effective_bandwidth(state, c.bandwidth)
            } else {
                c.bandwidth
            },
            name: c.key.name.clone(),
            // CTCSS mirrors the channel record verbatim (including
            // `None`, for which the UI forces the row to Off, as the
            // engine does). The voice squelch is the channel's own only
            // if it is in force: without one, and for one that the
            // detector refused, the UI shows the user's own setting.
            ctcss: c.ctcss,
            voice_squelch: state.radio.voice_squelch_override(),
            key: Some(c.key),
        },
        None => DspToUi::ScannerActiveChannelChanged {
            freq_hz: 0,
            demod_mode: sdr_types::DemodMode::Nfm,
            bandwidth: 0.0,
            name: String::new(),
            ctcss: None,
            voice_squelch: None,
            key: None,
        },
    };
    let _ = dsp_tx.send(msg);
}

/// A rejected hop still receives samples at the previous tune. Keep
/// the normal muted dwell and its timeout, ignoring those squelch edges.
pub(super) fn deliver_carrier(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, open: bool) {
    use sdr_scanner::SquelchState;
    if state.scan.retune_failed || !state.scan.scanner.is_enabled() {
        return;
    }
    let gated = state.radio.ctcss_mode() != sdr_radio::af_chain::CtcssMode::Off;
    let edge = if calibrating(state) || quiet_levels::undecided(state, open) {
        // Startup passthrough is not a carrier, even on a bookmark
        // without a tone. Wait for a measured threshold decision on
        // samples from after the hop.
        SquelchState::Calibrating
    } else if !open {
        // As in Cluster, a new carrier must prove its own tone and
        // voice. Closed IF blocks still feed the AF detectors.
        if (gated || state.radio.voice_squelch_mode().is_active())
            && state.radio.if_chain().squelch_ready()
        {
            state.radio.af_chain_mut().reset_squelch_history();
        }
        SquelchState::Closed
    } else if gated && !state.radio.ctcss_sustained() {
        SquelchState::PendingTone
    } else if !state.radio.voice_squelch_open() {
        SquelchState::PendingVoice
    } else {
        SquelchState::Open
    };
    if edge == state.scan.squelch {
        return;
    }
    let cmds = state
        .scan
        .scanner
        .handle_event(sdr_scanner::ScannerEvent::SquelchEdge(edge));
    state.scan.squelch = edge;
    apply_scanner_commands(state, dsp_tx, cmds);
}

/// Whether the scanner should treat the squelch as "carrier present".
///
/// `IfChain::squelch_open()` reports `true` whenever the squelch is not
/// gating at all (manual off and auto off), because nothing is muting.
/// Handing that to the scanner as an `Open` edge latched it in
/// `Listening` on the first channel forever (#755): only a squelch that is
/// actually gating can signal activity.
pub(super) fn scanner_carrier_present(gating: bool, open: bool) -> bool {
    gating && open
}

/// Why a scan that starts now can never stop on activity, if so. Without a
/// gating squelch there is no carrier detection, so the scanner can only hop
/// on dwell timeouts. Tell the user instead of looking broken (#755).
fn no_gate_warning(state: &DspState) -> Option<&'static str> {
    if !state.radio.any_squelch_preference() {
        return Some(
            "Scanner: enable manual or auto squelch so it can detect activity; \
             without it the scanner will only cycle through channels.",
        );
    }
    // The lookup builds a demodulator, so ask once for each mode.
    let modes: std::collections::HashSet<_> = state
        .scan
        .channels
        .iter()
        .filter(|channel| !state.scan.scanner.is_locked_out(&channel.key))
        .map(|channel| channel.demod_mode)
        .collect();
    let gated = |mode| sdr_radio::demod::squelch_allowed_for_mode(mode).unwrap_or(true);
    (!modes.is_empty() && !modes.into_iter().any(gated)).then_some(
        "Scanner: no channel in the scan has a mode with squelch, \
         so it cannot detect activity and will only cycle through channels.",
    )
}

/// Handler for `UiToDsp::SetScannerEnabled`, extracted from `handle_command`
/// (#816 PR B).
pub(super) fn handle_set_scanner_enabled(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    enabled: bool,
) {
    // Reject scanner enable while ACARS is engaged. The
    // reverse direction (refusing ACARS engage while
    // scanner is running) was added in CR round 16; this
    // closes the symmetric hole. Without it, enabling
    // scanner mid-engagement would retune the source via
    // apply_scanner_commands and violate the airband-lock
    // invariants the round 14-15 UiToDsp guards protect.
    // CR round 17 on PR #584.
    if enabled && state.acars.pre_lock.is_some() {
        tracing::warn!("scanner enable rejected: ACARS airband lock is active");
        let _ = dsp_tx.send(DspToUi::Error(
            "Scanner enable ignored: ACARS airband lock is active. \
             Disable ACARS first."
                .to_string(),
        ));
        return;
    }
    // Symmetric to Orbcomm's own scanner-running refusal in
    // `orbcomm::engage_orbcomm` — the scanner mutates frontend
    // decimation directly (this handler, on demod-mode hops), which
    // would fight the decim=1 Orbcomm forces while enabled. Issue
    // #865, CR round 3 (smoke-test fix).
    if enabled && state.orbcomm.enabled {
        tracing::warn!("scanner enable rejected: Orbcomm decode is active");
        let _ = dsp_tx.send(DspToUi::Error(
            "Scanner enable ignored: Orbcomm decode is active. Disable Orbcomm first.".to_string(),
        ));
        return;
    }
    if enabled {
        handoff_recording(state, dsp_tx);
    }
    if enabled && let Some(warning) = no_gate_warning(state) {
        let _ = dsp_tx.send(DspToUi::Error(warning.to_string()));
    }
    // Scanner ↔ transcription mutex was REMOVED — the two
    // are designed to coexist (issue #517).
    let cmds = state
        .scan
        .scanner
        .handle_event(sdr_scanner::ScannerEvent::SetEnabled(enabled));
    apply_scanner_commands(state, dsp_tx, cmds);
}

/// Close the UI stop fence with the actual tune after any restore or
/// late successful hop. Internal scanner handoffs do not request an ack.
pub(super) fn acknowledge_stop(state: &DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    let _ = dsp_tx.send(DspToUi::ScannerStopped(crate::messages::ScannerTune {
        center_hz: state.center_freq,
        vfo_hz: state.channel.vfo_offset,
        mode: state.radio.current_mode(),
        bandwidth: state.channel.bandwidth,
        ctcss: state.radio.ctcss_mode(),
        ctcss_sustained: state.radio.ctcss_sustained(),
        voice_squelch: state.radio.voice_squelch_mode(),
        voice_squelch_open: state.radio.voice_squelch_open(),
    }));
}

/// Both panel modes release manual writers and report the same UI handoff.
pub(super) fn handoff_recording(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    if stop_any_recording(state, dsp_tx) {
        let _ = dsp_tx.send(DspToUi::ScannerMutexStopped(
            ScannerMutexReason::RecordingStoppedForScanner,
        ));
    }
}

/// Handle `UiToDsp::SetScannerEnabled`. Sequential scanning cannot start
/// while Range Search owns the receiver.
pub(super) fn handle_scanner_switch(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    enabled: bool,
) {
    if enabled && cluster::range_active(state) {
        let _ = dsp_tx.send(DspToUi::Error(
            "Stop Range Search before scanning bookmarks".into(),
        ));
        return;
    }
    handle_set_scanner_enabled(state, dsp_tx, enabled);
    if !enabled {
        acknowledge_stop(state, dsp_tx);
    }
}

/// Handle `UiToDsp::UpdateScannerChannels`.
pub(super) fn handle_update_scanner_channels(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    channels: Vec<sdr_scanner::ScannerChannel>,
) {
    state.scan.channels.clone_from(&channels);
    let cmds = state
        .scan
        .scanner
        .handle_event(sdr_scanner::ScannerEvent::ChannelsChanged(channels));
    apply_scanner_commands(state, dsp_tx, cmds);
}

/// Handle `UiToDsp::LockoutScannerChannel`.
pub(super) fn handle_lockout_scanner_channel(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    key: sdr_scanner::ChannelKey,
) {
    let cmds = state
        .scan
        .scanner
        .handle_event(sdr_scanner::ScannerEvent::LockoutChannel(key));
    apply_scanner_commands(state, dsp_tx, cmds);
}

/// Handle `UiToDsp::UnlockScannerChannel`.
pub(super) fn handle_unlock_scanner_channel(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    key: sdr_scanner::ChannelKey,
) {
    let cmds = state
        .scan
        .scanner
        .handle_event(sdr_scanner::ScannerEvent::UnlockChannel(key));
    apply_scanner_commands(state, dsp_tx, cmds);
}

/// Advance the scanner's timers by one block of source samples.
pub(super) fn sample_tick(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, iq_count: usize) {
    quiet_levels::tick(state, iq_count);
    // Feed the sample tick into the scanner. Scanner uses this to
    // drive settle/dwell/hang countdowns — decoupled from radio
    // output. `NonZeroU32` enforces the rate invariant at the
    // event type level; if `state.sample_rate` ever truncates
    // to 0 we skip the tick and warn rather than panicking the
    // DSP thread. Any live source has a non-zero rate; this is
    // defense against future state-init bugs, not a hot-path
    // concern.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let sample_rate_u32 = state.sample_rate as u32;
    if let Some(sample_rate_hz) = std::num::NonZeroU32::new(sample_rate_u32) {
        #[allow(clippy::cast_possible_truncation)]
        let tick_cmds = state
            .scan
            .scanner
            .handle_event(sdr_scanner::ScannerEvent::SampleTick {
                samples_consumed: iq_count as u32,
                sample_rate_hz,
            });
        apply_scanner_commands(state, dsp_tx, tick_cmds);
    } else {
        tracing::warn!(
            sample_rate = state.sample_rate,
            "scanner sample tick skipped: source sample rate is 0 after u32 cast"
        );
    }
}
