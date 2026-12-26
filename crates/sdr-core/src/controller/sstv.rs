//! ISS SSTV decode tap — slowrx decoder bridge, per-pass statistics, and
//! SSTV event handling.

use super::{DspState, DspToUi, SstvDecoder, mpsc};
use crate::messages::SstvImageStart;

/// Per-SSTV-pass diagnostic counters. Reset between passes by
/// [`reset_imaging_decoders`] (which logs a summary first). Lets
/// a post-pass log analysis answer:
/// - "Did the satellite transmit at all?" (VIS count > 0)
/// - "How many complete images did we get?" (`image_complete_count`)
/// - "Did any decode get cut short?" (`lines_decoded` > 0 with
///   `image_complete_count` == 0 means partial — the duty-cycle
///   OFF window or the satellite going below horizon truncated a
///   mid-decode image).
///
/// All fields are pure observational counters — incremented from
/// the SSTV event loop in `sstv_decode_tap`. No processing impact.
/// Per #648.
#[derive(Debug, Default)]
pub(super) struct SstvPassStats {
    /// VIS headers detected since the last reset. Each detection
    /// indicates the start of a new image (Robot 36 / PD120 /
    /// Scottie / etc.).
    pub(super) vis_count: u32,
    /// Complete images decoded. A "complete" image is one where
    /// the decoder emitted `SstvEvent::ImageComplete` — partial
    /// images that ran out of audio mid-frame don't count here
    /// (use `lines_decoded` to see if any imagery was captured).
    pub(super) image_complete_count: u32,
    /// Images started from the lost-VIS fallback (`VisFallback`): the
    /// header's leaders arrived but its VIS bits didn't, so the decoder
    /// assumed the last mode it decoded. Counted separately from
    /// `vis_count` so the pass summary shows how often it saved an image.
    pub(super) vis_fallback_count: u32,
    /// Images started from the mode's line-sync rhythm (`SyncStart`): no
    /// header was heard at all (a fully faded header, or AOS mid-image).
    pub(super) sync_start_count: u32,
    /// Completed images not saved because their line-sync pulses never
    /// lined up (`SyncQuality::looks_like_noise`) — a VIS followed by a
    /// faded or ended transmission. Included in `image_complete_count`.
    pub(super) noise_images_dropped: u32,
    /// Total scan lines decoded across all images this pass
    /// (complete + partial). A pass with `vis_count > 0`,
    /// `image_complete_count == 0`, and `lines_decoded > 0` got
    /// imagery but lost it before the final scan-line — a hint
    /// that the pass elevation dropped or the duty-cycle OFF
    /// window started before image completion.
    pub(super) lines_decoded: u64,
}

impl SstvPassStats {
    /// Whether any SSTV event fired this pass. Drives the
    /// "log summary or skip" decision in [`reset_imaging_decoders`]
    /// — a no-op reset (e.g. between two non-SSTV passes) shouldn't
    /// emit a "0 / 0 / 0" log line and clutter the trace.
    pub(super) fn saw_any_event(&self) -> bool {
        self.vis_count > 0
            || self.vis_fallback_count > 0
            || self.sync_start_count > 0
            || self.image_complete_count > 0
            || self.lines_decoded > 0
    }

    /// Mutate counters for one [`slowrx::SstvEvent`]. Extracted from
    /// the inline match arms in `sstv_decode_tap` so the counter
    /// logic is testable without spinning up a real `SstvDecoder`
    /// (which would need synthetic SSTV-mode tone generation, a
    /// significant scaffolding investment that's deferred per #648).
    /// Per #648.
    pub(super) fn record_event(&mut self, event: &slowrx::SstvEvent) {
        match event {
            slowrx::SstvEvent::VisDetected { .. } => {
                self.vis_count += 1;
            }
            slowrx::SstvEvent::VisFallback { .. } => {
                self.vis_fallback_count += 1;
            }
            slowrx::SstvEvent::SyncStart { .. } => {
                self.sync_start_count += 1;
            }
            slowrx::SstvEvent::LineDecoded { .. } => {
                self.lines_decoded += 1;
            }
            slowrx::SstvEvent::ImageComplete { .. } => {
                self.image_complete_count += 1;
            }
            // `SstvEvent` is `#[non_exhaustive]` — silently ignore
            // future variants so a slowrx update doesn't require a
            // source change here. Same forward-compat stance as the
            // event-dispatch loop in `sstv_decode_tap`.
            _ => {}
        }
    }
}

/// ISS SSTV decode tap. Mirrors [`apt_decode_tap`]'s shape: lazy-init
/// the [`SstvDecoder`] at the `RadioModule`'s current audio sample
/// rate, downmix the post-`radio.process` stereo audio block to mono,
/// feed the decoder, and dispatch events through the DSP→UI channel.
///
/// Only runs in NFM mode — the SSTV 1200–2300 Hz subcarrier rides on
/// wide-FM-style audio which the NFM demod captures cleanly.
///
/// Events dispatched:
/// - `SstvEvent::LineDecoded` → calls `image_handle.write_line` if
///   the handle is wired; also sends `DspToUi::SstvLineDecoded` for
///   the viewer's redraw trigger.
/// - `SstvEvent::ImageComplete` → calls `image_handle.take_completed`
///   and sends `DspToUi::SstvImageComplete` so the wiring layer can
///   queue the completed image for LOS save.
/// - `SstvEvent::VisDetected` → logged via `tracing::info!` only.
///
/// Per epic #472.
pub(super) fn sstv_decode_tap(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    audio_count: usize,
) {
    // Lazy-init. Audio rate comes from `RadioModule::audio_sample_rate`
    // (typically 48 kHz, well within slowrx's accepted range).
    if state.sstv_decoder.is_none() {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rate_hz = state.radio.audio_sample_rate() as u32;
        // Guard against retry-spamming the warn log on a rate the
        // decoder will reject. Mirrors `apt_init_failed_at_rate`.
        if state.sstv_init_failed_at_rate == Some(rate_hz) {
            return;
        }
        match SstvDecoder::new(rate_hz) {
            Ok(mut decoder) => {
                tracing::info!("SSTV decoder initialised at {rate_hz} Hz");
                // Carry the last decoded mode across passes as the
                // lost-VIS fallback (see `sstv_last_vis_mode`).
                decoder.set_fallback_mode(state.sstv_last_vis_mode);
                // Demodulate the analytic signal: slowrx's real-signal
                // demod draws a diagonal cross-hatch in dark areas
                // (slowrx #71). Opt-in in the library, always on here.
                decoder.set_analytic_demod(true);
                state.sstv_decoder = Some(decoder);
                state.sstv_init_failed_at_rate = None;
            }
            Err(e) => {
                tracing::warn!("SSTV decoder init failed at {rate_hz} Hz: {e}");
                state.sstv_init_failed_at_rate = Some(rate_hz);
                return;
            }
        }
    }
    let Some(decoder) = state.sstv_decoder.as_mut() else {
        return;
    };

    // Mono downmix. SSTV is mono — averaging L+R is equivalent to
    // either channel for FM-demodulated audio. Mirrors `apt_mono_buf`.
    // Pre-gate audio for the same reason as the APT tap (#734).
    super::audio::downmix_pre_gate_mono(&state.radio, audio_count, &mut state.sstv_mono_buf);

    // `SstvDecoder::process` returns a `Vec<SstvEvent>` — iterate and
    // dispatch. `SstvEvent` is `#[non_exhaustive]`, so a wildcard arm
    // handles future mode additions without a compile break.
    for event in decoder.process(&state.sstv_mono_buf) {
        handle_sstv_event(state, dsp_tx, event);
    }
}

/// Dispatch one slowrx event: pass-stats bookkeeping, the shared
/// image buffer, and the UI notifications. Split out of
/// [`sstv_decode_tap`] so it can be exercised without a decoder.
pub(super) fn handle_sstv_event(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    event: slowrx::SstvEvent,
) {
    // Update per-pass diagnostic counters before dispatch — the
    // counters tell us at LOS how many VIS were detected, how
    // many images completed, and how many lines decoded across
    // all (complete + partial) images. Per #648.
    state.sstv_pass_stats.record_event(&event);
    match event {
        slowrx::SstvEvent::VisDetected {
            mode,
            sample_offset,
            hedr_shift_hz,
        } => on_vis_detected(state, dsp_tx, mode, sample_offset, hedr_shift_hz),
        ref e @ (slowrx::SstvEvent::VisFallback { .. } | slowrx::SstvEvent::SyncStart { .. }) => {
            on_headerless_start(state, dsp_tx, e);
        }
        slowrx::SstvEvent::LineDecoded {
            mode,
            line_index,
            ref pixels,
        } => on_sstv_line_decoded(state, dsp_tx, mode, line_index, pixels),
        slowrx::SstvEvent::ImageComplete {
            image,
            sync_quality,
            ..
        } => handle_sstv_image_complete(state, dsp_tx, image, sync_quality),
        // `SstvEvent` is `#[non_exhaustive]` — silently ignore future
        // variants so a slowrx update doesn't require a source change here.
        _ => {}
    }
}

/// An image started without a decoded VIS — the header's bits were lost
/// (`VisFallback`, with the leader's mistuning) or no header was heard at
/// all (`SyncStart`): log it and start the image in the last-seen mode.
///
/// Known limit of a `SyncStart` that joins a transmission mid-image:
/// slowrx starts at the first synced line and decodes a full image's
/// worth of lines from there, without watching for a new header while
/// it decodes. The image therefore overruns the transmission's real end
/// by the part that was missed, and a header arriving in that overrun
/// is not heard. Nothing at this layer can see the transmission
/// boundary, so the SSTV guide documents the limit; bounding a
/// sync-started image belongs in slowrx (jasonherald/slowrx.rs#144).
fn on_headerless_start(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    event: &slowrx::SstvEvent,
) {
    let (mode, sample_offset, start, hedr_shift_hz) = match *event {
        slowrx::SstvEvent::VisFallback {
            mode,
            sample_offset,
            hedr_shift_hz,
        } => (
            mode,
            sample_offset,
            SstvImageStart::LostVis,
            Some(hedr_shift_hz),
        ),
        slowrx::SstvEvent::SyncStart {
            mode,
            sample_offset,
        } => (mode, sample_offset, SstvImageStart::SyncRhythm, None),
        _ => return,
    };
    tracing::info!(
        ?mode,
        ?start,
        sample_offset,
        ?hedr_shift_hz,
        "SSTV image started without a decoded VIS — decoding in the last-seen mode"
    );
    start_sstv_image(state, dsp_tx, mode, start);
}

/// One decoded scan line: write it into the shared image handle (if the
/// UI wired one) and nudge the viewer to redraw. Split out of
/// [`handle_sstv_event`] per the 50-NLOC gate.
fn on_sstv_line_decoded(
    state: &DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    mode: slowrx::SstvMode,
    line_index: u32,
    pixels: &[[u8; 3]],
) {
    if let Some(ref handle) = state.sstv_image {
        // Derive width/height from the mode spec. The PD family (PD120 /
        // PD180 / PD240) is all 640 px wide; other modes vary.
        // `SstvMode` is `#[non_exhaustive]` so we use the spec helper
        // (`slowrx::for_mode`, re-exported at the crate root). Modes
        // slowrx shows taller than they're sent (Robot 12 / 8 B/W,
        // `line_height` 2) write each line into `line_height` rows.
        let spec = slowrx::for_mode(mode);
        let line_height = spec.line_height.max(1);
        let height = spec.image_lines * line_height;
        for row in line_index * line_height..(line_index + 1) * line_height {
            handle.write_line(row, spec.line_pixels, height, pixels);
        }
    }
    let _ = dsp_tx.send(DspToUi::SstvLineDecoded(line_index));
}

/// A decoded VIS: log it, remember its mode as the lost-VIS fallback, and
/// start the image. Split out of [`handle_sstv_event`] per the 50-NLOC
/// gate.
fn on_vis_detected(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    mode: slowrx::SstvMode,
    sample_offset: u64,
    hedr_shift_hz: f64,
) {
    tracing::info!(
        ?mode,
        sample_offset,
        hedr_shift_hz,
        "SSTV VIS detected — new image starting"
    );
    // Remember the mode as the lost-VIS fallback for the rest of this
    // pass and later ones: a station keeps its mode through an event, so
    // if a fade later wipes out a header's VIS bits, the decoder can
    // still start that image in this mode instead of losing it.
    state.sstv_last_vis_mode = Some(mode);
    if let Some(decoder) = state.sstv_decoder.as_mut() {
        decoder.set_fallback_mode(Some(mode));
    }
    start_sstv_image(state, dsp_tx, mode, SstvImageStart::Vis);
}

/// Start a new SSTV image: clear the shared buffer and surface the mode
/// in the viewer. A new VIS (or an assumed one) is a new image. The
/// shared buffer latches its geometry on the first row and only resets
/// on `take_completed` / `clear`, so an incomplete image (fade-out
/// mid-pass) followed by a different mode would otherwise have every row
/// of the new image silently dropped and the old rows saved as it (#736).
/// `start` says how the image was found so the viewer can flag a mode
/// no header named.
fn start_sstv_image(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    mode: slowrx::SstvMode,
    start: SstvImageStart,
) {
    if let Some(handle) = state.sstv_image.as_ref() {
        handle.discard_in_flight();
    }
    // `&'static str` because the slowrx mode name list is bounded and
    // stable. Per epic #472 mode-display follow-up.
    let _ = dsp_tx.send(DspToUi::SstvVisDetected {
        mode_label: sstv_mode_label(mode),
        start,
    });
}

/// Finish one decoded SSTV frame: drain the completed image out of
/// the shared handle (or fall back to the slowrx-owned buffer when no
/// handle is wired) and hand it to the UI for the LOS save — unless its
/// line-sync pulses never lined up, in which case the "image" is noise
/// (a VIS whose transmission faded or ended) and is dropped instead of
/// saved (slowrx #116). Split out of [`handle_sstv_event`] per CR on PR
/// #841.
fn handle_sstv_image_complete(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    image: slowrx::SstvImage,
    sync_quality: slowrx::SyncQuality,
) {
    // `take_completed` atomically swaps out the in-flight
    // pixel buffer and resets for the next VIS detection.
    // Move the completed image (via the shared handle's
    // take path) into the DspToUi message for the wiring
    // layer to save at LOS. If no handle is wired, fall
    // back to the slowrx-owned `image` directly.
    let completed = state
        .sstv_image
        .as_ref()
        .and_then(sdr_radio::sstv_image::SstvImageHandle::take_completed);
    if sync_quality.looks_like_noise() {
        tracing::info!(
            sync_quality = sync_quality.value(),
            "SSTV image looks like noise — not saving it"
        );
        state.sstv_pass_stats.noise_images_dropped += 1;
        return;
    }
    // Keep the handle's frame identity through GTK delivery. The slowrx
    // fallback still supplies display-height pixels for automatic pass saves.
    let completed = completed.unwrap_or_else(|| {
        let (width, height, pixels) = at_display_height(image);
        sdr_radio::sstv_image::CompletedSstvImage::for_save(width, height, pixels)
    });
    let _ = dsp_tx.send(DspToUi::SstvImageComplete(completed));
}

/// `image` as `(width, height, pixels)` at the height slowrx shows it:
/// each row repeated `line_height` times (twice for Robot 12 / 8 B/W,
/// once for every other mode).
fn at_display_height(image: slowrx::SstvImage) -> (u32, u32, Vec<[u8; 3]>) {
    let line_height = slowrx::for_mode(image.mode).line_height.max(1);
    if line_height == 1 || image.width == 0 {
        return (image.width, image.height, image.pixels);
    }
    let pixels = image
        .pixels
        .chunks(image.width as usize)
        .flat_map(|row| std::iter::repeat_n(row, line_height as usize).flatten())
        .copied()
        .collect();
    (image.width, image.height * line_height, pixels)
}

/// Map a [`slowrx::SstvMode`] to a `&'static str` mode name for
/// the UI's viewer-header display. The string list intentionally
/// uses `&'static str` (not `String`) because the slowrx mode
/// names are bounded and stable — VIS detect fires once per
/// image and we don't want to allocate per event.
///
/// Wildcard fallback `"SSTV"` covers future slowrx modes that
/// land before we add an explicit arm here. `SstvMode` is
/// `#[non_exhaustive]` so this match must always have one.
/// Per epic #472 mode-display follow-up.
pub(super) fn sstv_mode_label(mode: slowrx::SstvMode) -> &'static str {
    match mode {
        slowrx::SstvMode::Pd120 => "PD120",
        slowrx::SstvMode::Pd180 => "PD180",
        slowrx::SstvMode::Pd240 => "PD240",
        slowrx::SstvMode::Robot24 => "Robot 24",
        slowrx::SstvMode::Robot36 => "Robot 36",
        slowrx::SstvMode::Robot72 => "Robot 72",
        slowrx::SstvMode::Scottie1 => "Scottie 1",
        slowrx::SstvMode::Scottie2 => "Scottie 2",
        slowrx::SstvMode::ScottieDx => "Scottie DX",
        slowrx::SstvMode::Martin1 => "Martin 1",
        slowrx::SstvMode::Martin2 => "Martin 2",
        slowrx::SstvMode::Robot24Bw => "Robot 24 B/W",
        slowrx::SstvMode::Robot12Bw => "Robot 12 B/W",
        slowrx::SstvMode::Robot8Bw => "Robot 8 B/W",
        slowrx::SstvMode::Wraase120 => "Wraase SC-2 120",
        slowrx::SstvMode::Wraase180 => "Wraase SC-2 180",
        _ => "SSTV",
    }
}
