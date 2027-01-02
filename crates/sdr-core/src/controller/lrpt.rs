//! Meteor-M LRPT decode tap — bridges the post-VFO IQ buffer into the
//! QPSK demod / FEC pipeline and the shared `LrptImage` assembler.

use super::activity_log::{self, Part};
use super::{
    Complex, DspState, DspToUi, LrptDecoder, LrptDownlink, WefaxHandoff, finish_lrpt_image, mpsc,
};

/// What the engine keeps for the Meteor-M LRPT decode tap.
pub(super) struct State {
    /// Meteor-M LRPT decoder driver. Lazy-init when the demod
    /// mode first switches to `DemodMode::Lrpt`; teardown in
    /// `cleanup` (per-source-stop). The driver owns
    /// `LrptDemod` + `LrptPipeline` + the per-APID line-
    /// watermark map; the shared `LrptImage` handle is wired
    /// in from the UI side via `UiToDsp::SetLrptImage` so the
    /// live viewer reads from the same buffer this driver
    /// pushes lines into. Per epic #469 task 7.
    pub(super) decoder: Option<LrptDecoder>,
    /// Shared image handle the LRPT decoder pushes scan lines
    /// into. `None` until the UI side wires it via
    /// `UiToDsp::SetLrptImage`; in that case the controller
    /// simply doesn't run the LRPT tap (auto-record will set
    /// it at AOS, manual LRPT-mode use without a viewer is a
    /// silent-but-harmless state).
    pub(super) image: Option<sdr_radio::lrpt_image::LrptImage>,
    /// One-shot guard: set to `true` when `LrptDecoder::new`
    /// fails, so subsequent `lrpt_decode_tap` calls return
    /// early instead of retrying init (and warn-logging) on
    /// every IQ chunk. Cleared in `cleanup` so a fresh `Start`
    /// gets a fresh attempt. Mirrors `apt.init_failed_at_rate`
    /// — without this, a sustained init failure would spam the
    /// log at the IQ block rate (~100 Hz) until source-stop.
    /// Per `CodeRabbit` round 12 on PR #543.
    pub(super) init_failed: bool,
    /// Downlink profile the LRPT decoder should be built with on
    /// the next lazy-init. Set by `UiToDsp::SetLrptDownlink` from
    /// the wiring layer (which knows the current satellite from
    /// the `KnownSatellite` catalog). Manual reception starts with
    /// the same differential OQPSK profile as M2-3 and M2-4. A
    /// change here drops the existing decoder so the next IQ chunk
    /// re-inits with the new profile. Per #662 / #730.
    pub(super) downlink: LrptDownlink,
}

impl Default for State {
    /// No decoder and no image yet, and the downlink of manual reception.
    fn default() -> Self {
        Self {
            decoder: None,
            image: None,
            init_failed: false,
            downlink: LrptDownlink::METEOR_M2,
        }
    }
}

/// Meteor-M LRPT decode tap — IQ counterpart of [`apt_decode_tap`].
/// Lazy-initialises the decoder against the shared
/// `LrptImage` handle the wiring layer set via
/// `UiToDsp::SetLrptImage`, then streams the post-VFO IQ slice
/// (`radio_input` — already at 144 ksps thanks to the
/// `DemodMode::Lrpt` IF rate) through the full LRPT chain
/// (QPSK demod, FEC, image assembler). Emitted scan lines
/// land in the shared `LrptImage` for the live viewer to read.
///
/// Only runs when (a) `current_mode == DemodMode::Lrpt` and (b)
/// the wiring layer has handed us a `LrptImage` handle. Without
/// the handle, the tap is silent — manual LRPT-mode use without
/// a viewer harmlessly produces no output. Per epic #469 task 7.
///
/// Takes the decoder + image references directly (rather than
/// `&mut DspState`) so the call site can hold a live borrow of
/// `radio_input` — which itself points into a separate state
/// field (`channel.vfo_buf` or `bufs.processed`) — without violating
/// borrow-disjointness.
pub(super) fn lrpt_decode_tap(
    decoder_slot: &mut Option<LrptDecoder>,
    image: Option<&sdr_radio::lrpt_image::LrptImage>,
    radio_input: &[Complex],
    init_failed: &mut bool,
    downlink: LrptDownlink,
) {
    let Some(image) = image else {
        return;
    };
    // One-shot guard: a previous init attempt failed. Skip
    // until source-stop cleanup clears the flag, otherwise
    // we'd warn-log on every IQ chunk (~100 Hz). Per
    // `CodeRabbit` round 12 on PR #543 — mirrors the
    // `apt.init_failed_at_rate` guard on the APT side.
    if *init_failed {
        return;
    }
    if decoder_slot.is_none() {
        match LrptDecoder::new(image.clone(), downlink) {
            Ok(decoder) => {
                tracing::info!(
                    "LRPT decoder initialised at {} Hz IF rate, downlink = {downlink:?}",
                    sdr_dsp::lrpt::SAMPLE_RATE_HZ
                );
                *decoder_slot = Some(decoder);
            }
            Err(e) => {
                tracing::warn!("LRPT decoder init failed: {e}");
                *init_failed = true;
                return;
            }
        }
    }
    let Some(decoder) = decoder_slot.as_mut() else {
        return;
    };
    decoder.process(radio_input);
}

/// Handler for `UiToDsp::SetLrptImage`, extracted from `handle_command`
/// (#816 PR B).
pub(super) fn handle_set_lrpt_image(state: &mut DspState, image: sdr_radio::lrpt_image::LrptImage) {
    tracing::info!("LRPT image handle attached — decoder tap will push lines");
    state.lrpt.image = Some(image);
    // Decoder state intentionally NOT dropped here.
    // `AppState::lrpt_image` is a long-lived singleton
    // — every `SetLrptImage` carries the same handle —
    // so reattach is logically a no-op for the decoder.
    // Earlier draft dropped it defensively, but that
    // turned the round-11 (`CodeRabbit` PR #543)
    // defensive re-send in `open_lrpt_viewer_if_needed`
    // into a mid-pass decoder reset that lost Viterbi /
    // sync state on every viewer reuse. Decoder
    // lifecycle stays owned by source-stop cleanup —
    // same contract `ClearLrptImage` codifies (round 1).
}

/// Handler for `UiToDsp::SetLrptDownlink`, extracted from `handle_command`
/// (#816 PR B).
pub(super) fn handle_set_lrpt_downlink(
    state: &mut DspState,
    downlink: sdr_radio::lrpt_decoder::LrptDownlink,
) {
    tracing::info!("LRPT downlink profile set to {downlink:?}");
    // Drop the existing decoder iff the profile actually
    // changed — re-init lazily on the next IQ chunk with
    // the new chains. A no-op repeat (auto-record
    // re-sending the same profile across overlapping
    // passes) won't cost a Viterbi reset.
    if state.lrpt.downlink != downlink {
        state.lrpt.downlink = downlink;
        // The harvest holds back the in-progress row group
        // (#725); hand it to the viewer before the decoder
        // goes away.
        if let Some(decoder) = state.lrpt.decoder.as_mut() {
            decoder.flush_pending_lines();
        }
        activity_log::ended(state, Part::Lrpt, activity_log::DOWNLINK_CHANGED);
        state.lrpt.decoder = None;
        state.lrpt.init_failed = false;
    }
}

/// Handler for `UiToDsp::ClearLrptImage`, extracted from `handle_command`
/// (#816 PR B).
pub(super) fn handle_clear_lrpt_image(state: &mut DspState) {
    tracing::info!("LRPT image handle cleared — decoder tap is silent");
    state.lrpt.image = None;
    // Decoder state stays alive — the tap is already
    // disabled because `lrpt.image` is None, and
    // teardown / reset belong to the source-stop
    // cleanup path. Mirrors the APT decoder, which
    // also keeps its state across stop-listening /
    // resume-listening cycles so resumed listening
    // doesn't pay re-init cost. The `messages.rs`
    // doc-comment for `ClearLrptImage` codifies this
    // contract; an earlier draft contradicted it by
    // dropping the decoder here. Per CodeRabbit
    // round 1 on PR #543.
}

/// Handle `UiToDsp::BeginLrptPass`.
pub(super) fn handle_begin_lrpt_pass(
    state: &mut DspState,
    image: &sdr_radio::lrpt_image::LrptImage,
    from_wefax: bool,
) {
    // Ordered after `SetLrptDownlink` on this queue, so any
    // held-back rows of the previous profile's decoder have
    // already been flushed into `image` (CR on PR #806).
    if from_wefax && !matches!(state.wefax.handoff, Some(WefaxHandoff::Tuned)) {
        // The tune may have been lost before this queued reset.
        // Discard live rows without revoking a stopped manual pass.
        image.reset_decoder();
    } else {
        image.begin_scheduled_pass();
        // Even an unchanged downlink can have pending rows
        // from an earlier pass. Start its assembler afresh.
        activity_log::ended(state, Part::Lrpt, activity_log::PASS_BEGUN);
        state.lrpt.decoder = None;
        state.lrpt.init_failed = false;
        if from_wefax {
            state.wefax.handoff = Some(WefaxHandoff::Lrpt);
        }
    }
}

/// Handle `UiToDsp::FinalizeLrptPass`.
pub(super) fn handle_finalize_lrpt_pass(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    let image = finish_lrpt_image(state);
    let _ = dsp_tx.send(DspToUi::LrptPassFinalized(image));
}
