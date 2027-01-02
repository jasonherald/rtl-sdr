//! Transcription tap helpers.

use super::{DspToUi, activity_log, mpsc, stop_any_recording};

use super::{DspState, TRANSCRIPTION_FULL_WARN_INTERVAL};
use sdr_transcription::{TranscriptChannel, TranscriptionInput};
use std::sync::Arc;

/// The transcription tap: its channel to the worker and what it has sent.
pub(super) struct State {
    /// Transcription audio tap — when Some, audio is copied to this channel.
    pub(super) tx: Option<std::sync::mpsc::SyncSender<sdr_transcription::TranscriptionInput>>,
    /// Current confirmed visit, retained if transcription starts mid-call.
    pub(super) owner: sdr_transcription::TranscriptOwner,
    pub(super) boundary_pending: bool,
    /// At least one PCM block reached the worker since the last boundary.
    pub(super) pcm_sent: bool,
    /// Last known squelch gate state, used by the TRANSCRIPTION audio
    /// tap to decide when to emit `TranscriptionInput::SquelchOpened`
    /// / `SquelchClosed` edge messages. Independent of
    /// `scan.squelch` so toggling the transcription tap (which
    /// resets this tracker) doesn't fire a spurious scanner edge on
    /// the next block. Per `CodeRabbit` round 1 on PR #558.
    pub(super) squelch_was_open: bool,
    /// Most recent warning about a pending channel change or squelch edge.
    pub(super) full_warn_at: std::time::Instant,
    /// Count of warnings suppressed by the throttle since the
    /// last emitted warning. Logged alongside the next warn so
    /// the operator can see how bad the backpressure burst was
    /// rather than "one per second forever" obscuring the
    /// magnitude.
    pub(super) full_suppressed: u32,
    /// Blocks that the worker took since the app started, and those for
    /// which its queue had no room. For the log.
    pub(super) blocks_sent: u64,
    pub(super) blocks_dropped: u64,
}

impl State {
    /// The state of a new engine.
    pub(super) fn new() -> Self {
        Self {
            tx: None,
            owner: None,
            boundary_pending: false,
            pcm_sent: false,
            squelch_was_open: false,
            full_warn_at: std::time::Instant::now(),
            full_suppressed: 0,
            blocks_sent: 0,
            blocks_dropped: 0,
        }
    }
}

/// Stop the transcription tap. Returns `true` if it was active.
pub(super) fn stop_transcription(state: &mut DspState) -> bool {
    state.transcription.boundary_pending = false;
    state.transcription.pcm_sent = false;
    state.transcription.squelch_was_open = false;
    state.transcription.tx.take().is_some()
}

/// Stop the tap for another command than its own. `reason` is for the log.
pub(super) fn cut(state: &mut DspState, reason: &'static str) {
    if stop_transcription(state) {
        activity_log::transcription_stopped(reason);
    }
}

/// Handler for `UiToDsp::EnableTranscription`, extracted from `handle_command`
/// (#816 PR B).
pub(super) fn handle_enable_transcription(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    tx: std::sync::mpsc::SyncSender<sdr_transcription::TranscriptionInput>,
) {
    // Scanner ↔ transcription mutex was REMOVED — the two
    // are designed to coexist (issue #517 emits per-channel
    // markers in the transcript log when the scanner hops).
    // Recording ↔ transcription mutex still applies because
    // a running WAV writer + concurrent transcription tap
    // produced inconsistent audio flow in earlier rounds.
    // Recording ↔ transcription leg of the mutex. Both
    // `stop_any_recording` sends cover the UI (it emits
    // `AudioRecordingStopped` / `IqRecordingStopped`), so
    // the recording buttons flip off automatically.
    stop_any_recording(state, dsp_tx);
    // Reset the TRANSCRIPTION-side squelch edge tracker when a
    // new tap is wired up. Without this, a previous session
    // that ended with squelch open leaves the tracker `true`,
    // so the first chunk of the new session sees `now_open ==
    // was_open` and no SquelchOpened edge is emitted — the
    // offline Auto Break state machine would stay in Idle and
    // drop the entire current transmission until the next
    // open/close cycle. The SCANNER tracker
    // (`scan.squelch`) is intentionally NOT reset here:
    // doing so used to fire a spurious `ScannerEvent::SquelchEdge`
    // on the next block once the mutex was removed (the two
    // are now designed to coexist). Per CodeRabbit round 1 on
    // PR #558.
    state.transcription.pcm_sent = false;
    state.transcription.squelch_was_open = false;
    state.transcription.tx = Some(tx);
    state.transcription.boundary_pending = state.transcription.owner.is_some();
    send_pending_boundary(state);
    tracing::info!("transcription audio tap enabled");
}

/// Handler for `UiToDsp::DisableTranscription`, delegated from
/// `handle_command` (CR on PR #842). Unconditional tracker reset
/// mirrors the pre-#816 arm: even a disable with no active tap
/// leaves the edge tracker cleared.
pub(super) fn handle_disable_transcription(state: &mut DspState) {
    stop_transcription(state);
    tracing::info!("transcription audio tap disabled");
}

/// Called only for a confirmed hop or a return to manual reception.
/// Repeated selection of the same bookmark keeps its Auto Break tail.
pub(super) fn set_owner(state: &mut DspState, key: Option<&sdr_scanner::ChannelKey>) {
    match (state.transcription.owner.as_deref(), key) {
        (None, None) => return,
        (Some(old), Some(new)) if old.name == new.name && old.frequency_hz == new.frequency_hz => {
            return;
        }
        _ => {}
    }
    state.transcription.owner = key.map(|key| {
        Arc::new(TranscriptChannel {
            name: key.name.clone(),
            frequency_hz: key.frequency_hz,
            switched_at: std::time::SystemTime::now(),
        })
    });
    state.transcription.boundary_pending = state.transcription.tx.is_some();
    state.transcription.pcm_sent = false;
    state.transcription.squelch_was_open = false;
    send_pending_boundary(state);
}

/// Even an entirely silent scan interrupts the parked manual stream.
/// Finish its utterance before the gap, without inventing a channel.
pub(super) fn park_manual(state: &mut DspState) {
    if std::mem::take(&mut state.transcription.pcm_sent) {
        state.transcription.boundary_pending = true;
        state.transcription.squelch_was_open = false;
        send_pending_boundary(state);
    }
}

// Only the latest unsent visit is needed. No edges or PCM from any
// intervening visit can enter the queue while a boundary is pending.
fn send_pending_boundary(state: &mut DspState) -> bool {
    if state.transcription.boundary_pending {
        let change = TranscriptionInput::ChannelChanged(state.transcription.owner.clone());
        if !try_send(state, change) {
            return false;
        }
        state.transcription.boundary_pending = false;
    }
    true
}

fn try_send(state: &mut DspState, input: TranscriptionInput) -> bool {
    let Some(tx) = &state.transcription.tx else {
        return false;
    };
    // `None` for a boundary or an edge. A block without samples counts as none.
    let blocks = match &input {
        TranscriptionInput::Samples(samples) => Some(u64::from(!samples.is_empty())),
        _ => None,
    };
    match tx.try_send(input) {
        Ok(()) => {
            state.transcription.blocks_sent += blocks.unwrap_or(0);
            true
        }
        Err(mpsc::TrySendError::Disconnected(_)) => {
            stop_transcription(state);
            tracing::info!("transcription receiver disconnected, disabling tap");
            false
        }
        Err(mpsc::TrySendError::Full(_)) => {
            match blocks {
                Some(blocks) => state.transcription.blocks_dropped += blocks,
                None => warn_full(state),
            }
            false
        }
    }
}

fn warn_full(state: &mut DspState) {
    if state.transcription.full_warn_at.elapsed() >= TRANSCRIPTION_FULL_WARN_INTERVAL {
        let suppressed = std::mem::take(&mut state.transcription.full_suppressed);
        tracing::warn!(
            suppressed_in_window = suppressed,
            "transcription queue full, retrying boundary next block"
        );
        state.transcription.full_warn_at = std::time::Instant::now();
    } else {
        state.transcription.full_suppressed = state.transcription.full_suppressed.saturating_add(1);
    }
}

/// A boundary or an edge found no room, so the audio behind it is not sent.
fn held_back(state: &mut DspState) {
    if state.transcription.tx.is_some() {
        state.transcription.blocks_dropped += 1;
    }
}

fn ready(state: &mut DspState, open: bool, nfm: bool) -> bool {
    if state.transcription.tx.is_none() || !send_pending_boundary(state) {
        return false;
    }
    if open != state.transcription.squelch_was_open && nfm {
        let edge = if open {
            TranscriptionInput::SquelchOpened
        } else {
            TranscriptionInput::SquelchClosed
        };
        if !try_send(state, edge) {
            return false;
        }
    }
    state.transcription.squelch_was_open = open;
    true
}

/// The parked manual demodulator may be WFM. Cluster members are NFM
/// and only verified, audible blocks can open the transcription gate.
pub(super) fn send_cluster(state: &mut DspState, audible: bool, audio: &[sdr_types::Stereo]) {
    if ready(state, audible, true) {
        if !audible {
            return;
        }
        let samples = audio.iter().flat_map(|s| [s.l, s.r]).collect();
        if try_send(state, TranscriptionInput::Samples(samples)) {
            state.transcription.pcm_sent = true;
            return;
        }
    } else if audible && !audio.is_empty() {
        held_back(state);
    }
    // Never splice speech across a queue overrun. Before the first
    // successful packet there is nothing to split. Repeating the owner
    // and open edge at that point could starve PCM on a small queue.
    if std::mem::take(&mut state.transcription.pcm_sent) {
        state.transcription.boundary_pending = true;
        state.transcription.squelch_was_open = false;
    }
}

pub(super) fn send_block(state: &mut DspState, open: bool, count: usize) {
    let open = open && !state.scan.muted && !state.scan.retune_failed;
    // Keep the real post-close tail for Auto Break on the same channel.
    // Never feed settle transients, idle dwell or a rejected tune to ASR.
    let wanted =
        !state.scan.retune_failed && (!state.scan.muted || state.scan.scanner.is_transcript_tail());
    if !ready(
        state,
        open,
        state.radio.current_mode() == sdr_types::DemodMode::Nfm,
    ) {
        if wanted && count > 0 {
            held_back(state);
        }
        return;
    }
    if !wanted {
        return;
    }
    let samples = state.bufs.audio[..count]
        .iter()
        .flat_map(|s| [s.l, s.r])
        .collect();
    if try_send(state, TranscriptionInput::Samples(samples)) {
        state.transcription.pcm_sent = true;
    }
}
