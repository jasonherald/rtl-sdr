//! VAD-driven offline session — the session I/O thread that owns a
//! per-session Silero VAD, plus the exit-drain that flushes the last
//! in-flight utterance. Split out of `offline.rs` per the file-size
//! pass (issue #820).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;

use sherpa_onnx::OfflineRecognizer;

use crate::backend::{TranscriptionEvent, TranscriptionInput};
use crate::backends::audio_input::AudioInput;
use crate::denoise;
use crate::sherpa_model;

use super::super::host::{AUDIO_RECV_TIMEOUT, SessionParams};
use super::super::silero_vad::SherpaSileroVad;
use super::decode::DecodeRequest;

/// Initial capacity for the per-session resampled-mono scratch buffer.
const SESSION_MONO_BUFFER_CAPACITY: usize = 16_000;

/// VAD-driven offline session. Spawns a session I/O thread that builds
/// its own Silero and runs the VAD state machine; the current (host)
/// thread runs [`decoder_service_loop`](super::decode::decoder_service_loop) and performs the actual
/// `OfflineRecognizer::decode` calls for each segment the I/O thread
/// forwards.
///
/// (`pub(super)`: dispatched from the root `run_session`.)
///
/// Silero is built on the I/O thread (not the host thread) because
/// `SherpaSileroVad` is `!Send`, so owning it per-thread is simpler
/// than smuggling an `&mut` across the thread boundary. The ~50 ms
/// construction cost per session start is imperceptible next to the
/// model's own init time.
pub(super) fn run_session_vad(recognizer: &OfflineRecognizer, params: SessionParams) {
    let SessionParams {
        cancel,
        audio_rx,
        event_tx,
        noise_gate_ratio,
        vad_threshold,
        segmentation_mode: _,
        auto_break_thresholds: _,
        audio_enhancement,
    } = params;

    let (decode_tx, decode_rx) = mpsc::channel::<DecodeRequest>();

    // Spawn the session I/O thread. Owns the audio channel, builds its
    // own Silero VAD, and forwards ready-to-decode segments to the
    // decoder via `decode_tx`.
    let cancel_io = Arc::clone(&cancel);
    let event_tx_io = event_tx.clone();
    // Worker spawn + host-thread decoder service + join live in the
    // shared `run_with_session_io_worker` (Codacy clone detection on
    // PR #891); only the loop body differs per flavor.
    super::decode::run_with_session_io_worker(
        recognizer,
        &decode_rx,
        &event_tx,
        &cancel,
        move || {
            session_io_loop_vad(SessionIoVadParams {
                cancel: cancel_io,
                audio_rx,
                event_tx: event_tx_io,
                decode_tx,
                noise_gate_ratio,
                vad_threshold,
                audio_enhancement,
            });
        },
        "sherpa offline session ended",
    );
}

/// Parameters for the VAD-mode session I/O thread.
struct SessionIoVadParams {
    cancel: Arc<AtomicBool>,
    audio_rx: mpsc::Receiver<TranscriptionInput>,
    event_tx: mpsc::Sender<TranscriptionEvent>,
    decode_tx: mpsc::Sender<DecodeRequest>,
    noise_gate_ratio: f32,
    vad_threshold: f32,
    audio_enhancement: denoise::AudioEnhancement,
}

/// Session I/O loop for VAD segmentation. Runs on the spawned I/O
/// thread — owns the Silero VAD and drains the audio channel, pushing
/// each completed segment onto `decode_tx` for the host-thread
/// decoder service.
fn session_io_loop_vad(params: SessionIoVadParams) {
    let SessionIoVadParams {
        cancel,
        audio_rx,
        event_tx,
        decode_tx,
        noise_gate_ratio,
        vad_threshold,
        audio_enhancement,
    } = params;

    let Some(mut vad) = init_session_vad(vad_threshold, &event_tx) else {
        return;
    };

    AudioInput {
        rx: &audio_rx,
        cancel: &cancel,
        timeout: AUDIO_RECV_TIMEOUT,
    }
    .run_vad(
        &mut vad,
        Vec::with_capacity(SESSION_MONO_BUFFER_CAPACITY),
        |mono| denoise::apply(mono, audio_enhancement, noise_gate_ratio),
        |mono, channel| {
            decode_tx
                .send(DecodeRequest {
                    mono,
                    channel: channel.clone(),
                })
                .is_ok()
        },
    );
}

/// Build the per-session Silero VAD and emit the `Ready` event.
/// `None` = construction failed (already logged + surfaced as an
/// `Error` event) or the event channel is gone — the caller returns
/// either way. Split out of [`session_io_loop_vad`] per the 50-NLOC
/// gate (#820; the loop was a pre-existing over-gate function moved
/// by the split).
fn init_session_vad(
    vad_threshold: f32,
    event_tx: &mpsc::Sender<TranscriptionEvent>,
) -> Option<SherpaSileroVad> {
    // Build Silero on this thread. `SherpaSileroVad` holds an onnxruntime
    // session handle that is !Send by default, so we construct it here
    // rather than passing it in from the host thread.
    let vad_path = sherpa_model::silero_vad_path();
    let vad = match SherpaSileroVad::new(&vad_path, vad_threshold) {
        Ok(v) => v,
        Err(e) => {
            let msg = format!("Silero VAD creation failed on session start: {e}");
            tracing::error!(%msg);
            let _ = event_tx.send(TranscriptionEvent::Error(msg));
            return None;
        }
    };

    if event_tx.send(TranscriptionEvent::Ready).is_err() {
        return None;
    }
    Some(vad)
}
