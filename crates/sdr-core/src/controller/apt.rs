//! NOAA APT decode tap — bridges the post-VFO audio path into the APT
//! decoder and forwards finished scan lines to the UI.

use super::{AptDecoder, AptLine, DspState, DspToUi, READY_QUEUE_CAP, mpsc};

/// What the engine keeps for the NOAA APT decode tap.
#[derive(Default)]
pub(super) struct State {
    /// NOAA APT decoder, lazily constructed on first use. Fed
    /// from the post-`radio.process` audio path when the active
    /// demod mode is NFM (the only mode the APT 2400 Hz subcarrier
    /// rides through cleanly). Audio output rate is 48 kHz which
    /// is well above the decoder's 10.6 kHz input-rate floor.
    ///
    /// `None` means "not yet built" — built once, kept across
    /// demod-mode toggles so re-entering NFM during a pass picks
    /// up where it left off rather than restarting decoder state.
    /// Per epic #468 / ticket #482.
    pub(super) decoder: Option<AptDecoder>,
    /// Pre-allocated mono downmix buffer for the APT decoder
    /// input. Reused across DSP blocks; resized in place each
    /// call so we don't alloc inside the hot loop.
    pub(super) mono_buf: Vec<f32>,
    /// Pre-allocated output buffer for `AptDecoder::process`. Sized
    /// to match the decoder's internal queue cap (8 lines per the
    /// `AptDecoder` docs); the decoder won't emit more than this in
    /// a single call.
    pub(super) lines_buf: Vec<AptLine>,
    /// Most recent audio sample rate that `AptDecoder::new` rejected
    /// (or `None` if every prior init succeeded / hasn't been tried).
    /// Guards against the audio-block hot loop retrying — and
    /// log-spamming — on a rate the decoder will never accept (e.g.
    /// a future audio-rate change to something below the 4800 Hz
    /// Nyquist floor). Cleared in `cleanup` alongside the decoder
    /// reset so a fresh source restart always gets one fresh
    /// init attempt.
    pub(super) init_failed_at_rate: Option<u32>,
    /// Lines with a clear sync since the app started, for the log.
    pub(super) clear_lines: u64,
}

/// The sync quality from which a line counts as received. Real ones have
/// 0.7 to 0.95, and noise reaches 0.6 now and then.
pub(super) const CLEAR_SYNC_QUALITY: f32 = 0.7;

/// NOAA APT decode tap. Lazy-initialises the decoder at the
/// `RadioModule`'s current audio sample rate, downmixes the post-
/// `radio.process` stereo audio block to mono, runs the decoder,
/// and emits any newly-produced lines through the DSP→UI channel
/// as `DspToUi::AptLine`.
///
/// Per epic #468 / ticket #482. Caller must ensure
/// `audio_count > 0` and the active demod is NFM.
pub(super) fn apt_decode_tap(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    audio_count: usize,
) {
    // Lazy-init. Audio rate comes from `RadioModule::audio_sample_rate`
    // (typically 48 kHz, well above the decoder's 10.6 kHz floor).
    if state.apt.decoder.is_none() {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rate_hz = state.radio.audio_sample_rate() as u32;
        // Guard against retry-spamming the warn log on a rate the
        // decoder will reject. If we've already tried this exact
        // rate and it failed, silently bail until either the rate
        // changes (next-block check) or `cleanup` clears the cache.
        if state.apt.init_failed_at_rate == Some(rate_hz) {
            return;
        }
        match AptDecoder::new(rate_hz) {
            Ok(decoder) => {
                tracing::info!("APT decoder initialised at {rate_hz} Hz");
                state.apt.decoder = Some(decoder);
                state.apt.init_failed_at_rate = None;
                // Size the output slice to the decoder's documented
                // per-call emission cap so a single `process` call
                // can never need to flush.
                state
                    .apt
                    .lines_buf
                    .resize(READY_QUEUE_CAP, AptLine::default());
            }
            Err(e) => {
                tracing::warn!("APT decoder init failed at {rate_hz} Hz: {e}");
                state.apt.init_failed_at_rate = Some(rate_hz);
                return;
            }
        }
    }
    let Some(decoder) = state.apt.decoder.as_mut() else {
        return;
    };

    // Mono downmix. APT is mono by spec — averaging L+R is
    // equivalent to taking either channel for FM-demodulated
    // audio (both channels carry the same baseband signal once
    // any stereo pilot is filtered out by the channel filter).
    // `extend` over a `map` iterator is exact-size, so `Vec`'s
    // internal reserve is precise — no manual `reserve` needed.
    // Pre-gate audio: the speaker path zeroes on a closed power /
    // CTCSS / voice squelch, and the APT 2400 Hz subcarrier has no
    // speech cadence, so the gated buffer would feed the decoder
    // black lines on every fade (#734).
    super::audio::downmix_pre_gate_mono(&state.radio, audio_count, &mut state.apt.mono_buf);

    match decoder.process(&state.apt.mono_buf, &mut state.apt.lines_buf) {
        Ok(produced) => {
            // `mem::take` lifts each emitted line out by swapping in
            // `AptLine::default()` — moves ownership without the
            // ~2 KB clone. The next `process` call overwrites the
            // (now-default) slot regardless, so leaving an empty
            // line behind is harmless.
            for slot in state.apt.lines_buf.iter_mut().take(produced) {
                let line = std::mem::take(slot);
                state.apt.clear_lines += u64::from(line.sync_quality >= CLEAR_SYNC_QUALITY);
                let _ = dsp_tx.send(DspToUi::AptLine(Box::new(line)));
            }
        }
        Err(e) => {
            tracing::warn!("APT decode failed: {e}");
        }
    }
}
