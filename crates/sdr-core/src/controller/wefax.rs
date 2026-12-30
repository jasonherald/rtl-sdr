//! HF radiofax (WEFAX) decode tap — bridges the post-demod USB audio
//! path into the [`WefaxDecoder`] and forwards decoded scan lines,
//! decoder-state transitions, and completed charts to the UI.
//! Mirrors [`super::sstv::sstv_decode_tap`]'s shape as closely as the
//! two decoders' APIs allow. Issue #877.

use super::{DspState, DspToUi, WefaxDecoder, WefaxHandoff, WefaxLine, mpsc};
use sdr_dsp::wefax::{PIXELS_PER_LINE, WefaxPresenceDetector, WefaxState};
use sdr_radio::wefax_image::{MAX_WEFAX_LINES, WefaxImageHandle};

/// What the engine keeps for the HF radiofax (WEFAX) decode tap.
#[derive(Default)]
pub(super) struct State {
    /// HF radiofax (WEFAX) decoder. Lazy-init on first
    /// `wefax_decode_tap` call at the `RadioModule`'s current audio
    /// sample rate (typically 48 kHz). `None` means "not yet
    /// built" — built once, kept across demod-mode toggles so
    /// re-entering WEFAX mode during a session picks up where it
    /// left off. Mirrors `sstv.decoder`. Issue #877.
    pub(super) decoder: Option<WefaxDecoder>,
    pub(super) handoff: Option<WefaxHandoff>,
    /// Pre-allocated mono downmix buffer for the WEFAX decoder
    /// input. Reused across DSP blocks, resized in place each call
    /// so we don't alloc inside the hot loop. Mirrors
    /// `sstv.mono_buf` / `apt.mono_buf`.
    pub(super) mono_buf: Vec<f32>,
    /// Pre-allocated output buffer for `WefaxDecoder::process`.
    /// Sized on first successful init. Mirrors `apt.lines_buf`.
    pub(super) lines_buf: Vec<WefaxLine>,
    /// Most recent audio sample rate that `WefaxDecoder::new`
    /// rejected, or `None` if every prior init succeeded / hasn't
    /// been tried. Guards against the audio-block hot loop
    /// retrying (and warn-logging) on a rate the decoder will
    /// never accept. Mirrors `sstv.init_failed_at_rate` /
    /// `apt.init_failed_at_rate`. Issue #877.
    pub(super) init_failed_at_rate: Option<u32>,
    /// Shared WEFAX image handle. `None` until the UI side wires
    /// it via `UiToDsp::SetWefaxImage`; when `None` the decode tap
    /// still runs (so decoder state is preserved) but line writes
    /// and chart-complete sends are silently skipped. Mirrors
    /// `sstv.image`. Issue #877.
    pub(super) image: Option<sdr_radio::wefax_image::WefaxImageHandle>,
    /// Last `WefaxState` reported to the UI. Used to edge-detect
    /// phase transitions (Idle / Phasing / Imaging / Stopped) so
    /// `DspToUi::WefaxState` is only sent on change rather than on
    /// every audio block. Issue #877.
    pub(super) last_reported: Option<WefaxState>,
    /// Fax-subcarrier presence detector, fed the same pre-gate mono
    /// buffer as `wefax.decoder`. Lazy-init alongside the decoder
    /// (same audio sample rate) so the two never disagree on rate.
    /// `None` means "not yet built". Per #913.
    pub(super) presence: Option<WefaxPresenceDetector>,
    /// FM acquisition or imaging has confirmed this channel. A fade
    /// clears the carrier reading, but only a decoder reset starts a
    /// new scan candidate.
    pub(super) channel_confirmed: bool,
    /// Last presence value reported to the UI. Used to edge-detect
    /// `DspToUi::WefaxPresence` sends, mirroring `wefax.last_reported`.
    /// Per #913.
    pub(super) presence_last: Option<bool>,
}

/// Max scan lines a single [`WefaxDecoder::process`] call can emit
/// into `wefax.lines_buf`. WEFAX runs at 120 lines/minute (2 lines
/// per second); an audio block is far shorter than half a second in
/// practice, so lines-per-call is almost always 0 or 1. Generous
/// headroom, allocated once — mirrors the sizing philosophy behind
/// `sdr_dsp::apt::READY_QUEUE_CAP`.
const WEFAX_LINES_BUF_CAP: usize = 8;

/// Cadence, in decoded lines, of the throttled progress log. At 120 lpm
/// this fires roughly once per 50 s so a live reception is visible in the
/// logs without flooding at the per-line rate.
const WEFAX_PROGRESS_LOG_INTERVAL_LINES: u32 = 100;

/// HF radiofax decode tap. Lazy-inits the [`WefaxDecoder`] at the
/// `RadioModule`'s current audio sample rate, downmixes the post-
/// `radio.process` stereo audio block to mono, feeds the decoder,
/// and dispatches produced lines / state changes / completed charts
/// through the DSP→UI channel.
///
/// Runs whenever the active demod is `DemodMode::Wefax`, independent
/// of whether a `WefaxImageHandle` is wired: the decoder keeps
/// running (preserving phasing/imaging state) even with no live
/// viewer open, and only the handle-dependent writes are skipped.
/// Per issue #877.
pub(super) fn wefax_decode_tap(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    audio_count: usize,
) {
    if state.wefax.handoff.is_some()
        || (state.wefax.decoder.is_none() && !init_wefax_decoder(state))
    {
        return;
    }
    let Some(decoder) = state.wefax.decoder.as_mut() else {
        return;
    };

    // Mono downmix, pre-gate for the same reason as the APT/SSTV
    // taps (#734): the fax subcarrier has no speech cadence, so the
    // gated (squelch-zeroed) buffer would feed the decoder black
    // lines on every fade.
    super::audio::downmix_pre_gate_mono(&state.radio, audio_count, &mut state.wefax.mono_buf);

    let produced = match decoder.process(&state.wefax.mono_buf, &mut state.wefax.lines_buf) {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!("WEFAX decode failed: {e}");
            return;
        }
    };

    // Presence is judged on the block just decoded and fed back to the
    // decoder, which frames charts on it (#921). Lines this block produced
    // belong to the chart that was imaging, so they're written before any
    // completion the presence verdict triggers is flushed.
    let present = update_presence(state);
    let boundary_flushed = emit_lines(state, dsp_tx, produced);
    emit_state_if_changed(state, dsp_tx);
    emit_complete_if_ready(state, dsp_tx, boundary_flushed);
    emit_presence_if_changed(state, dsp_tx, present);
}

/// The decoder counts carrier time even when manual tuning missed the
/// preamble. Auto-catch needs modulation to acquire, then follows the
/// carrier through phasing, imaging and the wait between charts. Each
/// scan candidate resets the decoder and must qualify independently.
fn update_presence(state: &mut DspState) -> Option<bool> {
    let detector = state.wefax.presence.as_mut()?;
    let acquired = detector.update(&state.wefax.mono_buf);
    let carrier = detector.has_carrier();
    let decoder = state.wefax.decoder.as_mut()?;
    decoder.observe_presence(carrier, state.wefax.mono_buf.len());
    state.wefax.channel_confirmed |= acquired || decoder.state() == WefaxState::Imaging;
    Some(state.wefax.channel_confirmed && carrier)
}

/// Lazy-init `state.wefax.decoder`. Caches a failing rate in
/// `wefax.init_failed_at_rate` so the audio-block hot loop doesn't
/// retry (and warn-log) construction on every block. Mirrors
/// `apt_decode_tap` / `sstv_decode_tap`'s init guard.
fn init_wefax_decoder(state: &mut DspState) -> bool {
    // Follow the actual pre-gate audio block rate even when a caller
    // configures audio output differently from the 48 kHz WEFAX IF.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rate_hz = state.radio.audio_sample_rate() as u32;
    if state.wefax.init_failed_at_rate == Some(rate_hz) {
        return false;
    }
    match WefaxDecoder::new(rate_hz) {
        Ok(decoder) => {
            tracing::info!("WEFAX decoder initialised at {rate_hz} Hz");
            state.wefax.decoder = Some(decoder);
            state.wefax.init_failed_at_rate = None;
            state
                .wefax
                .lines_buf
                .resize(WEFAX_LINES_BUF_CAP, WefaxLine::default());
            // Presence detector shares the decoder's rate and lifecycle —
            // rebuilt alongside it so the two never observe different
            // sample rates. Per #913.
            state.wefax.presence = Some(WefaxPresenceDetector::new(f64::from(rate_hz)));
            state.wefax.presence_last = None;
            true
        }
        Err(e) => {
            tracing::warn!("WEFAX decoder init failed at {rate_hz} Hz: {e}");
            state.wefax.init_failed_at_rate = Some(rate_hz);
            false
        }
    }
}

/// Write the `produced` newly-decoded lines into the shared image
/// handle (if wired) and notify the UI of each. `mem::take` lifts
/// each line out of the pre-allocated buffer by swapping in
/// `WefaxLine::default()`, avoiding a ~1.8 KB clone per line —
/// mirrors `apt_decode_tap`'s emission loop.
///
/// A line with `line_index == 0` is the first line of a new chart. If
/// the previous chart is still buffered (it ended earlier in this same
/// decode block), it is flushed first so the new chart's rows can't
/// overwrite it. Returns whether that happened, so
/// [`emit_complete_if_ready`] doesn't flush the new chart as well.
fn emit_lines(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, produced: usize) -> bool {
    let mut boundary_flushed = false;
    for slot in state.wefax.lines_buf.iter_mut().take(produced) {
        let line = std::mem::take(slot);
        if let Some(handle) = state.wefax.image.as_ref() {
            let (row, cap_rollover) = image_row(line.line_index);
            if line.line_index == 0 {
                boundary_flushed |= flush_completed(handle, dsp_tx);
            } else if cap_rollover {
                flush_completed(handle, dsp_tx);
            }
            #[allow(clippy::cast_possible_truncation)]
            handle.write_line(row, PIXELS_PER_LINE as u32, &line.pixels);
        }
        // Throttled progress log so a live reception is visible in the
        // logs without flooding at the per-line rate.
        if line.line_index % WEFAX_PROGRESS_LOG_INTERVAL_LINES == 0 {
            tracing::debug!(line = line.line_index, "WEFAX line decoded");
        }
        let _ = dsp_tx.send(DspToUi::WefaxLineDecoded(line.line_index));
    }
    boundary_flushed
}

/// Send `DspToUi::WefaxState` when the decoder's phase changed since
/// the last check. Edge-triggered so the channel isn't flooded at
/// the audio-block rate.
fn emit_state_if_changed(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) {
    let Some(decoder) = state.wefax.decoder.as_ref() else {
        return;
    };
    let current = decoder.state();
    if state.wefax.last_reported != Some(current) {
        // Log the phase transition (Idle → Phasing → Imaging → Stopped).
        // The `WefaxState` message only reaches the live viewer; this log
        // is the sole record for headless / log-based debugging of a live
        // reception.
        tracing::debug!(from = ?state.wefax.last_reported, to = ?current, "WEFAX decoder state changed");
        state.wefax.last_reported = Some(current);
        let _ = dsp_tx.send(DspToUi::WefaxState(current));
    }
}

/// Drain the decoder's one-shot "chart complete" flag and, if a
/// shared image handle is wired, hand the finished chart to the UI.
/// The flag is always drained (even with no handle wired) so a
/// handle attached mid-chart later doesn't see a stale completion.
/// `boundary_flushed` (from [`emit_lines`]) means the finished chart
/// was already handed off and the buffer now holds the *next* chart,
/// so only the flag is drained.
fn emit_complete_if_ready(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    boundary_flushed: bool,
) {
    let Some(decoder) = state.wefax.decoder.as_mut() else {
        return;
    };
    // Drain first, unconditionally — the flag is one-shot.
    if !decoder.take_chart_complete() || boundary_flushed {
        return;
    }
    if let Some(handle) = state.wefax.image.as_ref() {
        flush_completed(handle, dsp_tx);
    }
}

/// Row for `line_index` in the image buffer, which is capped at
/// [`MAX_WEFAX_LINES`], and whether the line starts a fresh image. A chart
/// running past the cap (no end ever detected) is saved in cap-sized parts
/// instead of having everything past the cap silently dropped (#921).
/// Pure; unit-tested.
fn image_row(line_index: u32) -> (u32, bool) {
    let row = line_index % MAX_WEFAX_LINES;
    (row, row == 0 && line_index > 0)
}

/// Hand the finished in-flight image (if any) to the UI for saving,
/// resetting the buffer for the next one. Returns whether an image
/// was handed off (`false` when the buffer was empty).
fn flush_completed(handle: &WefaxImageHandle, dsp_tx: &mpsc::Sender<DspToUi>) -> bool {
    let Some(completed) = handle.take_completed() else {
        return false;
    };
    let (width, height) = (completed.width, completed.height);
    tracing::info!(width, height, "WEFAX chart complete");
    let _ = dsp_tx.send(DspToUi::WefaxImageComplete(completed));
    true
}

/// Emit `DspToUi::WefaxPresence` only on a hysteresis-gated presence
/// change (`present` comes from [`update_presence`]). Per #913.
fn emit_presence_if_changed(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    present: Option<bool>,
) {
    let Some(current) = present else {
        return;
    };
    if let Some(edge) = presence_edge(&mut state.wefax.presence_last, current) {
        let _ = dsp_tx.send(DspToUi::WefaxPresence(edge));
    }
}

/// Emit only when presence changed. Pure; unit-tested.
fn presence_edge(last: &mut Option<bool>, current: bool) -> Option<bool> {
    if *last == Some(current) {
        None
    } else {
        *last = Some(current);
        Some(current)
    }
}

/// Handle `UiToDsp::SetWefaxImage`.
pub(super) fn handle_set_wefax_image(state: &mut DspState, handle: WefaxImageHandle) {
    tracing::info!("WEFAX image handle attached — decoder tap will push lines");
    state.wefax.image = Some(handle);
    // Decoder state intentionally NOT dropped here — same
    // contract as `SetSstvImage`. Issue #877.
}

/// Handle `UiToDsp::ClearWefaxImage`.
pub(super) fn handle_clear_wefax_image(state: &mut DspState) {
    tracing::info!("WEFAX image handle cleared — line writes silently discarded");
    state.wefax.image = None;
    // Decoder stays alive — mirrors `ClearSstvImage`. Issue #877.
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{
        DspState, DspToUi, MAX_WEFAX_LINES, PIXELS_PER_LINE, WefaxDecoder, WefaxLine,
        WefaxPresenceDetector, WefaxState, emit_complete_if_ready, emit_lines, image_row, mpsc,
        presence_edge, update_presence,
    };
    use sdr_radio::wefax_image::WefaxImage;

    /// Audio rate the tap runs the decoder at in production.
    const TEST_AUDIO_RATE_HZ: u32 = 48_000;

    /// One tenth of a second. The test frequencies fit a whole number
    /// of cycles so repeating the block introduces no phase changes.
    #[allow(clippy::cast_possible_truncation)]
    fn tone_block(hz: f64) -> Vec<f32> {
        (0..TEST_AUDIO_RATE_HZ / 10)
            .map(|i| {
                let t = f64::from(i) / f64::from(TEST_AUDIO_RATE_HZ);
                (std::f64::consts::TAU * hz * t).sin() as f32
            })
            .collect()
    }

    #[test]
    fn wefax_uniform_audio_preserves_manual_start_and_active_chart() {
        let (mut state, _, _) = state_with_image();
        state.wefax.decoder = Some(WefaxDecoder::new(TEST_AUDIO_RATE_HZ).unwrap());
        state.wefax.presence = Some(WefaxPresenceDetector::new(f64::from(TEST_AUDIO_RATE_HZ)));
        state.wefax.mono_buf = tone_block(1900.0);

        // Auto-catch cannot acquire this carrier. A manual tune still
        // counts continuous reception from the first tonal streak.
        for _ in 0..400 {
            assert_eq!(update_presence(&mut state), Some(false));
        }
        for _ in 0..3 {
            update_presence(&mut state);
        }
        assert_eq!(
            state.wefax.decoder.as_ref().unwrap().state(),
            WefaxState::Imaging
        );

        // A short fade drops the carrier but leaves the chart open. The
        // uniform signal must be usable again without another FM sweep.
        state.wefax.mono_buf.fill(0.0);
        for _ in 0..6 {
            update_presence(&mut state);
        }
        assert!(!state.wefax.presence.as_ref().unwrap().has_carrier());
        state.wefax.mono_buf = tone_block(1900.0);
        for _ in 0..3 {
            update_presence(&mut state);
        }
        // Longer than both the catcher's five ticks and the decoder's
        // 90-second chart boundary. Neither should report signal loss.
        for _ in 0..920 {
            assert_eq!(update_presence(&mut state), Some(true));
        }
        let decoder = state.wefax.decoder.as_mut().unwrap();
        assert_eq!(decoder.state(), WefaxState::Imaging);
        assert!(!decoder.take_chart_complete());
    }

    fn process_block(state: &mut DspState) -> bool {
        state
            .wefax
            .decoder
            .as_mut()
            .unwrap()
            .process(&state.wefax.mono_buf, &mut [])
            .unwrap();
        update_presence(state).unwrap()
    }

    /// A carrier that returns before the catcher's timeout must keep
    /// the channel through the decoder's unaligned start.
    fn assert_carrier_recovers(state: &mut DspState) {
        state.wefax.mono_buf.fill(0.0);
        for _ in 0..9 {
            process_block(state);
        }
        assert!(
            !process_block(state),
            "carrier loss must still reach the UI"
        );
        assert!(!state.wefax.presence.as_ref().unwrap().has_carrier());
        assert_ne!(
            state.wefax.decoder.as_ref().unwrap().state(),
            WefaxState::Imaging
        );
        state.wefax.mono_buf = tone_block(1900.0);
        for _ in 0..3 {
            process_block(state);
        }
        for _ in 0..400 {
            assert!(process_block(state), "lost the channel after a brief fade");
        }
        assert_eq!(
            state.wefax.decoder.as_ref().unwrap().state(),
            WefaxState::Imaging
        );
    }

    #[test]
    fn wefax_returning_carrier_recovers_during_phasing() {
        let (mut state, _, _) = state_with_image();
        assert!(super::init_wefax_decoder(&mut state));
        // Four phasing lines qualify the channel but fall short of the
        // six votes needed to enter imaging. Place a 25 ms white pulse
        // 100 ms into each half-second line.
        let black = tone_block(1500.0);
        let white = tone_block(2300.0);
        for block in 0..20 {
            state.wefax.mono_buf.clone_from(&black);
            if block % 5 == 1 {
                let n = white.len() / 4;
                state.wefax.mono_buf[..n].copy_from_slice(&white[..n]);
            }
            process_block(&mut state);
        }
        assert_eq!(
            state.wefax.decoder.as_ref().unwrap().state(),
            WefaxState::Phasing
        );
        assert!(state.wefax.presence.as_ref().unwrap().is_present());
        assert_carrier_recovers(&mut state);
    }

    #[test]
    fn wefax_returning_carrier_holds_a_completed_channel_until_retune() {
        let (mut state, _, _) = state_with_image();
        assert!(super::init_wefax_decoder(&mut state));
        let decoder = state.wefax.decoder.as_mut().unwrap();
        decoder.observe_presence(true, 40 * TEST_AUDIO_RATE_HZ as usize);
        state.wefax.mono_buf = tone_block(1900.0);
        for _ in 0..3 {
            process_block(&mut state);
        }
        assert_eq!(
            state.wefax.decoder.as_ref().unwrap().state(),
            WefaxState::Imaging
        );

        // Stop the first chart, then lose the carrier for less than the
        // catcher's five-second timeout while waiting for the next chart.
        state.wefax.mono_buf = tone_block(sdr_dsp::wefax::STOP_TONE_HZ);
        process_block(&mut state);
        process_block(&mut state);
        assert!(state.wefax.decoder.as_mut().unwrap().take_chart_complete());
        assert_carrier_recovers(&mut state);

        state.center_freq = 6_340_500.0;
        super::super::source::commit_center_tune(&mut state, 9_110_000.0);
        assert!(state.wefax.decoder.is_none());
        assert!(state.wefax.presence.is_none());
        assert!(super::init_wefax_decoder(&mut state));
        state.wefax.mono_buf = tone_block(1900.0);
        for _ in 0..15 {
            assert!(!process_block(&mut state), "stale lock on a new channel");
        }
    }

    /// A fresh `DspState` with a WEFAX image handle wired.
    fn state_with_image() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
        let (dsp_tx, dsp_rx) = mpsc::channel::<DspToUi>();
        let mut state = DspState::new(dsp_tx.clone()).unwrap();
        state.wefax.image = Some(WefaxImage::new().handle());
        (state, dsp_tx, dsp_rx)
    }

    /// Every completed image the tap handed to the UI, as (height, pixels).
    fn completions(rx: &mpsc::Receiver<DspToUi>) -> Vec<(u32, Vec<u8>)> {
        rx.try_iter()
            .filter_map(|m| match m {
                DspToUi::WefaxImageComplete(chart) => Some((chart.height, chart.pixels)),
                _ => None,
            })
            .collect()
    }

    /// Heights of every completed image the tap handed to the UI.
    fn completed_heights(rx: &mpsc::Receiver<DspToUi>) -> Vec<u32> {
        completions(rx).into_iter().map(|(h, _)| h).collect()
    }

    /// A decoder whose current chart has just ended (via the presence
    /// gap), so its one-shot completion flag is set.
    fn decoder_with_completed_chart() -> WefaxDecoder {
        let mut decoder = WefaxDecoder::new(TEST_AUDIO_RATE_HZ).unwrap();
        let one_sec = TEST_AUDIO_RATE_HZ as usize;
        // Sustained presence with no lock starts imaging (unaligned)…
        for _ in 0..60 {
            decoder.observe_presence(true, one_sec);
        }
        // …and a gap longer than the chart-gap threshold ends the chart.
        for _ in 0..120 {
            decoder.observe_presence(false, one_sec);
        }
        decoder
    }

    #[allow(clippy::cast_possible_truncation)]
    const WIDTH: u32 = PIXELS_PER_LINE as u32;

    #[test]
    fn next_chart_in_the_same_block_does_not_overwrite_the_finished_one() {
        let (mut state, dsp_tx, dsp_rx) = state_with_image();
        state.wefax.decoder = Some(decoder_with_completed_chart());
        // The finished chart's rows are already buffered…
        let handle = state.wefax.image.clone().unwrap();
        for row in 0..3 {
            handle.write_line(row, WIDTH, &[50u8; PIXELS_PER_LINE]);
        }
        // …and the same decode block also produced the next chart's first
        // lines (`line_index` restarts at 0).
        state.wefax.lines_buf = (0..2)
            .map(|line_index| WefaxLine {
                pixels: [220u8; PIXELS_PER_LINE],
                line_index,
                ..WefaxLine::default()
            })
            .collect();

        let boundary_flushed = emit_lines(&mut state, &dsp_tx, 2);
        emit_complete_if_ready(&mut state, &dsp_tx, boundary_flushed);

        let done = completions(&dsp_rx);
        assert_eq!(done.len(), 1, "the finished chart is saved exactly once");
        assert_eq!(done[0].0, 3);
        assert!(
            done[0].1.iter().all(|&p| p == 50),
            "the finished chart's rows are intact"
        );
        let next = handle.snapshot().unwrap();
        assert_eq!(next.height, 2, "the new chart keeps its first lines");
        assert!(next.pixels.iter().all(|&p| p == 220));
    }

    #[test]
    fn emit_lines_saves_and_starts_a_fresh_image_at_the_cap() {
        let (mut state, dsp_tx, dsp_rx) = state_with_image();
        let indices = [
            MAX_WEFAX_LINES - 2,
            MAX_WEFAX_LINES - 1,
            MAX_WEFAX_LINES,
            MAX_WEFAX_LINES + 1,
        ];
        state.wefax.lines_buf = indices
            .iter()
            .map(|&line_index| WefaxLine {
                line_index,
                ..WefaxLine::default()
            })
            .collect();

        emit_lines(&mut state, &dsp_tx, indices.len());

        assert_eq!(
            completed_heights(&dsp_rx),
            vec![MAX_WEFAX_LINES],
            "the full first part is saved once when the cap is crossed"
        );
        let next = state.wefax.image.as_ref().unwrap().snapshot().unwrap();
        assert_eq!(next.height, 2, "lines past the cap start a fresh image");
        assert_eq!(next.width, WIDTH);
    }

    #[test]
    fn chart_ended_by_a_presence_gap_is_flushed_to_the_ui() {
        let (mut state, dsp_tx, dsp_rx) = state_with_image();
        state.wefax.decoder = Some(decoder_with_completed_chart());
        let handle = state.wefax.image.as_ref().unwrap();
        handle.write_line(0, WIDTH, &[200u8; PIXELS_PER_LINE]);
        handle.write_line(1, WIDTH, &[200u8; PIXELS_PER_LINE]);

        emit_complete_if_ready(&mut state, &dsp_tx, false);

        assert_eq!(
            completed_heights(&dsp_rx),
            vec![2],
            "the chart is handed off"
        );
        assert!(
            state.wefax.image.as_ref().unwrap().snapshot().is_none(),
            "the buffer is reset for the next chart"
        );
        // The completion flag is one-shot: a second check sends nothing.
        emit_complete_if_ready(&mut state, &dsp_tx, false);
        assert_eq!(completed_heights(&dsp_rx), [] as [u32; 0]);
    }

    #[test]
    fn image_row_rolls_over_into_a_fresh_image_at_the_cap() {
        assert_eq!(
            image_row(0),
            (0, false),
            "a chart's first line is not a rollover"
        );
        assert_eq!(image_row(MAX_WEFAX_LINES - 1), (MAX_WEFAX_LINES - 1, false));
        assert_eq!(
            image_row(MAX_WEFAX_LINES),
            (0, true),
            "cap reached → new image"
        );
        assert_eq!(image_row(MAX_WEFAX_LINES + 7), (7, false));
        assert_eq!(image_row(2 * MAX_WEFAX_LINES), (0, true));
    }

    #[test]
    fn presence_edge_only_fires_on_change() {
        let mut last = None;
        assert_eq!(presence_edge(&mut last, false), Some(false)); // first observation emits
        assert_eq!(presence_edge(&mut last, false), None); // unchanged
        assert_eq!(presence_edge(&mut last, true), Some(true)); // rising edge
        assert_eq!(presence_edge(&mut last, true), None);
        assert_eq!(presence_edge(&mut last, false), Some(false)); // falling edge
    }
}
