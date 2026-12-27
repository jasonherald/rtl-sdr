//! Streaming session loop for Zipformer (and future Parakeet-TDT).
//!
//! Runs on the sherpa-host worker thread. Each visit with audio gets a
//! fresh `OnlineStream` from the shared `OnlineRecognizer`.

use std::sync::atomic::Ordering;
use std::sync::mpsc;

use sherpa_onnx::{OnlineRecognizer, OnlineRecognizerConfig, OnlineStream};

use crate::backend::TranscriptionEvent;
use crate::backends::audio_input::{AudioInput, BatchEnd};
use crate::sherpa_model::{self, ModelFilePaths, SherpaModel};
use crate::{TranscriptOwner, denoise};

use super::host::{AUDIO_RECV_TIMEOUT, SHERPA_SAMPLE_RATE_HZ, SessionParams};

/// Endpoint detection rule defaults — match upstream sherpa-onnx examples.
const RULE1_MIN_TRAILING_SILENCE: f32 = 2.4;
const RULE2_MIN_TRAILING_SILENCE: f32 = 1.2;
const RULE3_MIN_UTTERANCE_LENGTH: f32 = 20.0;

/// Initial capacity for the per-session resampled-mono scratch buffer.
const SESSION_MONO_BUFFER_CAPACITY: usize = 16_000;

/// ONNX Runtime threads per recognizer. Sherpa is fast enough on CPU
/// that one thread is sufficient and avoids competing with the audio
/// pipeline.
const SHERPA_NUM_THREADS: i32 = 1;

/// Build the `OnlineRecognizerConfig` for a streaming transducer model.
///
/// Note: `BackendConfig::silence_threshold` is intentionally NOT honored here
/// because sherpa-onnx's `OnlineRecognizer` has native endpoint detection
/// (via `rule1`/`rule2`/`rule3_min_trailing_silence`) that handles silence
/// at the model level. Adding an RMS-based pre-gate would mask short pauses
/// inside utterances and confuse the streaming decoder. The Whisper backend
/// uses `silence_threshold` because Whisper has no built-in VAD.
pub(super) fn build_recognizer_config(
    model: SherpaModel,
    provider: &str,
) -> OnlineRecognizerConfig {
    let ModelFilePaths::Transducer {
        encoder,
        decoder,
        joiner,
        tokens,
    } = sherpa_model::model_file_paths(model)
    else {
        unreachable!("streaming::build_recognizer_config called with non-Transducer model")
    };

    let mut config = OnlineRecognizerConfig::default();
    config.model_config.transducer.encoder = Some(encoder.to_string_lossy().into_owned());
    config.model_config.transducer.decoder = Some(decoder.to_string_lossy().into_owned());
    config.model_config.transducer.joiner = Some(joiner.to_string_lossy().into_owned());
    config.model_config.tokens = Some(tokens.to_string_lossy().into_owned());
    config.model_config.provider = Some(provider.to_owned());
    config.model_config.num_threads = SHERPA_NUM_THREADS;
    // Per-model mel dimension: Zipformer exports use the default 80,
    // Nemotron's cache-aware streaming export uses 128. A mismatch
    // decodes silently to garbage rather than erroring. Per #853.
    config.feat_config.feature_dim = model.feature_dim();
    config.enable_endpoint = true;
    config.decoding_method = Some("greedy_search".to_owned());
    config.rule1_min_trailing_silence = RULE1_MIN_TRAILING_SILENCE;
    config.rule2_min_trailing_silence = RULE2_MIN_TRAILING_SILENCE;
    config.rule3_min_utterance_length = RULE3_MIN_UTTERANCE_LENGTH;

    config
}

/// Feed each visit until cancelled or the audio channel disconnects.
pub(super) fn run_session(recognizer: &OnlineRecognizer, params: SessionParams) {
    let SessionParams {
        cancel,
        audio_rx,
        event_tx,
        noise_gate_ratio,
        vad_threshold: _,
        segmentation_mode,
        auto_break_thresholds: _,
        audio_enhancement,
    } = params;

    if segmentation_mode == crate::backend::SegmentationMode::AutoBreak {
        let msg = "streaming models do not support Auto Break segmentation \
                   — they have their own endpoint detection. Use SegmentationMode::Vad.";
        tracing::error!(%msg);
        let _ = event_tx.send(TranscriptionEvent::Error(msg.to_owned()));
        return;
    }

    if event_tx.send(TranscriptionEvent::Ready).is_err() {
        return;
    }
    let input = AudioInput {
        rx: &audio_rx,
        cancel: &cancel,
        timeout: AUDIO_RECV_TIMEOUT,
    };
    let mut session = StreamingSession {
        recognizer,
        event_tx,
        channel: None,
        stream: None,
        last_partial: String::new(),
    };
    let mut mono = Vec::with_capacity(SESSION_MONO_BUFFER_CAPACITY);
    loop {
        // Squelch close commits the current hypothesis even when static
        // prevents the model's own silence-based endpoint (#853).
        let end = input.batch(&mut mono, true);
        if !mono.is_empty() {
            denoise::apply(&mut mono, audio_enhancement, noise_gate_ratio);
            session.feed(&mono, &cancel);
        }
        if cancel.load(Ordering::Relaxed) || end == BatchEnd::Closed {
            session.finish(false);
            return;
        }
        session.handle_boundary(end, !mono.is_empty());
    }
}

struct StreamingSession<'a> {
    recognizer: &'a OnlineRecognizer,
    event_tx: mpsc::Sender<TranscriptionEvent>,
    channel: TranscriptOwner,
    stream: Option<OnlineStream>,
    last_partial: String,
}

impl StreamingSession<'_> {
    fn feed(&mut self, mono: &[f32], cancel: &std::sync::atomic::AtomicBool) {
        let stream = self
            .stream
            .get_or_insert_with(|| self.recognizer.create_stream());
        stream.accept_waveform(SHERPA_SAMPLE_RATE_HZ, mono);
        while self.recognizer.is_ready(stream) {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            self.recognizer.decode(stream);
        }
        if let Some(result) = self.recognizer.get_result(stream) {
            let trimmed = result.text.trim();
            if !trimmed.is_empty() && trimmed != self.last_partial {
                self.last_partial.clear();
                self.last_partial.push_str(trimmed);
                let _ = self.event_tx.send(TranscriptionEvent::Partial {
                    text: self.last_partial.clone(),
                });
            }
        }
    }

    fn handle_boundary(&mut self, end: BatchEnd, fed: bool) {
        if let BatchEnd::Switch(next) = end {
            self.finish(true);
            self.channel = next;
        } else if let Some(stream) = &self.stream
            && (end == BatchEnd::SquelchClosed || (fed && self.recognizer.is_endpoint(stream)))
        {
            commit_utterance(
                self.recognizer,
                stream,
                &mut self.last_partial,
                &self.event_tx,
                &self.channel,
            );
        }
    }

    // A normal endpoint reset can retain unconsumed feature frames.
    // Finish the old input and start fresh for the next scanner visit.
    fn finish(&mut self, flush: bool) {
        if let Some(stream) = self.stream.take() {
            if flush {
                stream.input_finished();
                while self.recognizer.is_ready(&stream) {
                    self.recognizer.decode(&stream);
                }
            }
            finalize_session(
                self.recognizer,
                &stream,
                &self.last_partial,
                &self.event_tx,
                &self.channel,
            );
            self.last_partial.clear();
        }
    }
}

/// Commit the in-flight utterance: drain any decodable frames so the
/// hypothesis includes the last audio before the boundary, emit the
/// most recent non-empty text as a final `Text` event, then reset the
/// stream and the partial tracker for the next utterance. Shared by
/// the model-endpoint path (pauses within a transmission) and the
/// squelch-close path (end of a transmission).
fn commit_utterance(
    recognizer: &OnlineRecognizer,
    stream: &OnlineStream,
    last_partial: &mut String,
    event_tx: &mpsc::Sender<TranscriptionEvent>,
    channel: &TranscriptOwner,
) {
    while recognizer.is_ready(stream) {
        recognizer.decode(stream);
    }
    if let Some(result) = recognizer.get_result(stream) {
        let trimmed = result.text.trim();
        if !trimmed.is_empty() {
            last_partial.clear();
            last_partial.push_str(trimmed);
        }
    }
    if !last_partial.is_empty() {
        let timestamp = crate::util::wall_clock_timestamp();
        tracing::debug!(%timestamp, text = %last_partial, "sherpa committed utterance");
        let _ = event_tx.send(TranscriptionEvent::Text {
            timestamp,
            channel: channel.clone(),
            text: last_partial.clone(),
        });
    }
    recognizer.reset(stream);
    last_partial.clear();
}

/// Commit any in-flight partial hypothesis as a final `Text` event before
/// the session ends. Called from both the cancel and disconnect exit paths.
fn finalize_session(
    recognizer: &OnlineRecognizer,
    stream: &OnlineStream,
    last_partial: &str,
    event_tx: &mpsc::Sender<TranscriptionEvent>,
    channel: &TranscriptOwner,
) {
    let final_text = recognizer
        .get_result(stream)
        .map(|r| r.text.trim().to_owned())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| last_partial.to_owned());

    if !final_text.is_empty() {
        let timestamp = crate::util::wall_clock_timestamp();
        tracing::debug!(%timestamp, text = %final_text, "sherpa finalizing on session end");
        let _ = event_tx.send(TranscriptionEvent::Text {
            timestamp,
            channel: channel.clone(),
            text: final_text,
        });
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::TranscriptionInput;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    fn read_batch(
        rx: &mpsc::Receiver<TranscriptionInput>,
        cancel: &AtomicBool,
        mono: &mut Vec<f32>,
    ) -> BatchEnd {
        AudioInput {
            rx,
            cancel,
            timeout: AUDIO_RECV_TIMEOUT,
        }
        .batch(mono, true)
    }

    #[test]
    fn drain_stops_at_scanner_and_manual_boundaries() {
        let (tx, rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let next = Some(crate::backend::test_channel("B", 146_530_000));
        tx.send(samples(6)).unwrap();
        tx.send(TranscriptionInput::ChannelChanged(next.clone()))
            .unwrap();
        tx.send(samples(12)).unwrap();
        tx.send(TranscriptionInput::ChannelChanged(None)).unwrap();
        let mut mono = Vec::new();
        assert_eq!(read_batch(&rx, &cancel, &mut mono), BatchEnd::Switch(next));
        assert_eq!(mono.len(), 2);
        assert_eq!(read_batch(&rx, &cancel, &mut mono), BatchEnd::Switch(None));
        assert_eq!(mono.len(), 4);
    }

    /// Interleaved stereo at the pipeline AF rate downsamples to at
    /// least one mono sample per frame pair — enough to observe that
    /// sample batches actually landed in `mono_buf`.
    fn samples(n_frames: usize) -> TranscriptionInput {
        TranscriptionInput::Samples(vec![0.1_f32; n_frames * 2])
    }

    #[test]
    fn drain_stops_at_squelch_close_without_dropping_it() {
        // Codacy round 1 on PR #862: a SquelchClosed arriving while
        // samples are batched must be REPORTED, not discarded — and
        // messages after the boundary belong to the next transmission
        // and must stay queued.
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        tx.send(samples(64)).unwrap();
        tx.send(TranscriptionInput::SquelchClosed).unwrap();
        tx.send(samples(64)).unwrap();

        let mut mono = Vec::new();
        let outcome = read_batch(&rx, &cancel, &mut mono);

        assert_eq!(outcome, BatchEnd::SquelchClosed);
        assert!(!mono.is_empty(), "pre-boundary audio batched");
        // The post-boundary batch is still queued for the next loop
        // iteration.
        assert!(matches!(rx.try_recv(), Ok(TranscriptionInput::Samples(_))));
    }

    #[test]
    fn drain_ignores_squelch_open_and_batches_all_samples() {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        tx.send(TranscriptionInput::SquelchOpened).unwrap();
        tx.send(samples(64)).unwrap();
        tx.send(samples(64)).unwrap();

        let mut mono = Vec::new();
        let outcome = read_batch(&rx, &cancel, &mut mono);

        assert_eq!(outcome, BatchEnd::More);
        assert!(rx.try_recv().is_err(), "channel fully drained");
        assert_ne!(mono, [] as [f32; 0]);
    }

    #[test]
    fn drain_reports_cancellation() {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(true));
        tx.send(samples(64)).unwrap();

        let mut mono = Vec::new();
        let outcome = read_batch(&rx, &cancel, &mut mono);
        assert_eq!(outcome, BatchEnd::Closed);
    }
}
