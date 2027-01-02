//! What each block of demodulated audio feeds: the level meter, the
//! image decoders, scanner and squelch status, transcription, the audio
//! tap, the recorder and the speaker.

use super::{
    DspState, DspToUi, apt_decode_tap, audio, mpsc, radio, recording_write_error_message, scanner,
    scanner_carrier_present, sstv_decode_tap, transcription, wefax_decode_tap,
};

/// Run every consumer of one demodulated block, in the order they depend
/// on each other.
pub(super) fn audio_block(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    audio_count: usize,
) {
    publish_signal_level(state, dsp_tx, audio_count);
    image_taps(state, dsp_tx, audio_count);

    // Deliver scanner edges before publishing AF status. Losing
    // a carrier resets tone evidence for the next transmission.
    // Transcription tracks raw IF separately, including ungated
    // manual audio, and cannot suppress scanner edges (#558).
    let now_open = state.radio.if_chain().squelch_open();
    let scanner_open = scanner_carrier_present(state.radio.if_chain().squelch_active(), now_open);
    scanner::deliver_carrier(state, dsp_tx, scanner_open);

    radio::publish_squelch_status(state, dsp_tx);

    // Keep ownership, squelch edges and pre-volume PCM ordered.
    transcription::send_block(state, now_open, audio_count);

    feed_audio_tap(state, audio_count);
    record_audio(state, dsp_tx, audio_count);
    audio::play(state, dsp_tx, audio_count);
}

fn publish_signal_level(state: &DspState, dsp_tx: &mpsc::Sender<DspToUi>, audio_count: usize) {
    // Compute signal level for SNR display (before volume).
    if audio_count > 0 {
        let sum_sq: f32 = state.bufs.audio[..audio_count]
            .iter()
            .map(|s| s.l * s.l + s.r * s.r)
            .sum();
        #[allow(clippy::cast_precision_loss)]
        let rms = (sum_sq / (2.0 * audio_count as f32)).sqrt();
        let level_db = 20.0 * rms.max(f32::MIN_POSITIVE).log10();
        let _ = dsp_tx.send(DspToUi::SignalLevel(level_db));
    }
}

/// The image decoders that read demodulated audio: APT and SSTV in NFM,
/// WEFAX in its own mode.
fn image_taps(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, audio_count: usize) {
    // NOAA APT decode tap (#482). Only runs in
    // NFM mode — the APT 2400 Hz subcarrier rides
    // on a Wide-FM-style demod with a narrow
    // (~38 kHz) channel filter, which the user's
    // NFM mode is set up for. WFM's deemphasis
    // would smear the subcarrier; AM/SSB don't
    // demodulate it at all. Pre-volume audio
    // (this point) so the volume knob doesn't
    // affect decode quality. Worker is the DSP
    // thread — `AptDecoder` is internally
    // single-threaded which fits perfectly.
    if audio_count > 0 && state.radio.current_mode() == sdr_types::DemodMode::Nfm {
        apt_decode_tap(state, dsp_tx, audio_count);
        // ISS SSTV decode tap (#472). Also NFM-gated —
        // the SSTV 1200–2300 Hz subcarrier rides the
        // same wide-FM audio path as NOAA APT. Both
        // decoders run in parallel when in NFM mode;
        // only one will see a valid VIS header for
        // the active signal, so the other runs cheaply
        // as a no-op pass through the correlator.
        sstv_decode_tap(state, dsp_tx, audio_count);
    }

    // HF radiofax (WEFAX) decode tap (#877). WEFAX is
    // its own `DemodMode` (a locked-passband USB demod
    // over the 1500-2300 Hz fax subcarrier band) rather
    // than riding NFM like APT/SSTV, so this is a
    // separate gate rather than joining the NFM block
    // above.
    if audio_count > 0 && state.radio.current_mode() == sdr_types::DemodMode::Wefax {
        wefax_decode_tap(state, dsp_tx, audio_count);
    }
}

fn feed_audio_tap(state: &mut DspState, audio_count: usize) {
    // Generic audio tap: downsample to 16 kHz mono
    // and try_send. Pre-volume (like the transcription
    // tap) so the consumer's recognizer sees the raw
    // demod output regardless of how the user has
    // set the volume slider. `try_send` with
    // `TrySendError::Full` → drop the chunk rather
    // than block — the DSP thread MUST NOT stall on
    // a slow consumer. A recognizer can tolerate
    // occasional frame drops; audio underruns are
    // much worse.
    if let Some(ref tx) = state.audio_tap.tx {
        // Upper bound on output size — the phase-
        // carrying resampler may write fewer than
        // this depending on the carried phase, so
        // we truncate to the returned count
        // before sending.
        let mono_cap = state.bufs.audio[..audio_count]
            .len()
            .div_ceil(sdr_dsp::convert::AUDIO_TAP_DECIMATION_FACTOR);
        let mut mono = vec![0.0_f32; mono_cap];
        match sdr_dsp::convert::stereo_48k_to_mono_16k(
            &state.bufs.audio[..audio_count],
            &mut mono,
            &mut state.audio_tap.phase,
        ) {
            Ok(n) => {
                mono.truncate(n);
                // Skip the send on an empty chunk
                // (short input + unfavorable phase
                // can produce zero output on a
                // given call). Sending an empty
                // Vec would wake the dispatcher
                // for no reason.
                if mono.is_empty() {
                    // no-op
                } else {
                    match tx.try_send(mono) {
                        Ok(()) => state.audio_tap.blocks_sent += 1,
                        // A slow consumer must not hold up the block
                        // loop, so its chunk is dropped and counted.
                        Err(std::sync::mpsc::TrySendError::Full(_)) => {
                            state.audio_tap.blocks_dropped += 1;
                        }
                        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                            state.audio_tap.tx = None;
                            tracing::info!("audio tap receiver disconnected, disabling");
                        }
                    }
                }
            }
            Err(e) => {
                // Sizing bug — the buffer is sized by
                // the same div_ceil expression as the
                // resampler's own calculation, so
                // this arm should be unreachable.
                // Log once and disable the tap.
                state.audio_tap.tx = None;
                tracing::error!(?e, "audio tap resampler failed");
            }
        }
    }
}

fn record_audio(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, audio_count: usize) {
    // Write to audio recording file BEFORE the
    // volume scale (closes #532). The recorder is
    // a diagnostic artifact — it should capture
    // what the demodulator produced, not what the
    // speaker played. A muted overnight pass used
    // to fill 200+ MB of disk with all-zero
    // samples; the user only discovered the bug
    // when they tried to replay the WAV. Now the
    // recording is independent of the volume knob,
    // matching the APT decoder tap (line ~2632)
    // which is also pre-volume.
    if let Some(writer) = &mut state.recording.audio_writer
        && let Err(e) = writer.write_stereo(&state.bufs.audio[..audio_count])
    {
        tracing::warn!("audio recording write error: {e}");
        state.recording.audio_writer = None;
        let _ = dsp_tx.send(DspToUi::Error(recording_write_error_message("Audio", &e)));
        let _ = dsp_tx.send(DspToUi::AudioRecordingStopped);
    }
}
