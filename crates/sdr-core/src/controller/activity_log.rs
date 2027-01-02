//! What the decoders and the audio path did, in the log: sums at a fixed
//! interval while the receiver plays, and the rest of them when a decoder
//! or a sink ends.
//!
//! A period in which nothing was counted gets no line. So a decoder that is
//! on and hears nothing is silent here. Look for its start: `bank
//! initialised` for ACARS and Orbcomm, `decoder initialised` for the others.
//! The health lines tell the level at that time.
//!
//! The lines:
//!
//! - `decoder summary`, with the `decoder` and its counts:
//!   - `acars`: `messages`, and `outputs_dropped` for those that the file
//!     and the network feed did not get.
//!   - `orbcomm`: `packets` that were good, `repaired` of them, and
//!     `checksum_failed`.
//!   - `apt`: `clear_lines`. The decoder runs on every NFM channel and gives
//!     lines from noise too, so only those with a clear sync count.
//!   - `lrpt`: `lines` of all channels, `frames_decoded`, `frames_failed`,
//!     `rotation_locks`, `rotation_rehunts` and `sync_timeouts`.
//!   - `sstv`: `headers`, the images without one in `fallback_starts` and
//!     `sync_starts`, `lines`, `images`, and `noise_images` of them that
//!     were not saved. The sums of a whole pass are in `SSTV pass summary`.
//!   - `wefax`: `lines` and `charts`.
//! - `WEFAX decoder state changed` and `WEFAX signal`, as soon as they do.
//! - `audio summary`: what was lost on the way to the speaker, and what the
//!   taps got. The audio that flows is in `pipeline rates`.
//!   - `overrun_samples`: the sink's buffer was full, and lost its oldest.
//!   - `silence_samples`: the audio server asked for more than there was, and
//!     silence was played instead. `silence_gaps` is how many stretches of it
//!     began, so many short clicks differ from one long gap. A closed squelch
//!     and a muted scanner send silence of their own, which is not counted.
//!     With one tuned channel there should be next to none once Play has
//!     begun. A cluster scan or a Range Search with several windows sends
//!     nothing while a window settles, so there each hop is a gap, and the
//!     scan is healthy.
//!   - The samples count a stereo pair as two. Only the local sink has these
//!     three.
//!   - `transcript_blocks`, `transcript_dropped`: blocks that the
//!     transcription took, and those for which its queue had no room.
//!   - `tap_blocks`, `tap_dropped`: the same for the generic audio tap.
//! - `audio write failed`: the sink refused a block, but lives.
//! - `transcription stopped`: the engine took the audio away from it, with a
//!   `reason`. Its own switch has a line at `info`.
//!
//! `period_ms` is how long the counts took, from the last summaries or from
//! the end of the decoder or sink before this one. `reason` is there only in a last
//! summary:
//!
//! - `source_stopped`, `source_switch`: the receiver stopped, or gave way to
//!   another kind of source. Every decoder ends.
//! - `between_passes`: all image decoders start afresh.
//! - `command`: the lock of ACARS or Orbcomm was released.
//! - `retuned`: an Orbcomm bank was built again for another rate or center.
//! - `downlink_changed`, `pass_begun`: a new LRPT decoder follows.
//! - `sink_stopped`, `sink_changed`, `sink_failed`: of the audio sink.

use std::time::Instant;

use sdr_radio::lrpt_decoder::FecStats;
use sdr_sink_audio::Losses;
use sdr_types::SinkError;
use sdr_types::diag::{self, HEALTH_SUMMARY_INTERVAL, RateLimit};

use super::scanner::log::shared::millis;
use super::source::Ended;
use super::{DspState, audio, transcription};

pub(super) const COMMAND: &str = "command";
pub(super) const SOURCE_STOPPED: &str = "source_stopped";
pub(super) const SOURCE_SWITCH: &str = "source_switch";
pub(super) const BETWEEN_PASSES: &str = "between_passes";
pub(super) const RETUNED: &str = "retuned";
pub(super) const DOWNLINK_CHANGED: &str = "downlink_changed";
pub(super) const PASS_BEGUN: &str = "pass_begun";
pub(super) const SINK_STOPPED: &str = "sink_stopped";
pub(super) const SINK_CHANGED: &str = "sink_changed";
pub(super) const SINK_FAILED: &str = "sink_failed";
pub(super) const MODE_CHANGED: &str = "mode_changed";
pub(super) const RECORDING: &str = "recording";

/// The most `audio write failed` lines in one window of the limit.
const MAX_WRITE_LINES: u32 = 1;

/// Who has counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Acars,
    Orbcomm,
    Apt,
    Lrpt,
    Sstv,
    Wefax,
    Audio,
}

const ALL: [Part; 7] = [
    Part::Acars,
    Part::Orbcomm,
    Part::Apt,
    Part::Lrpt,
    Part::Sstv,
    Part::Wefax,
    Part::Audio,
];

/// What was counted since each decoder or sink started, in the order of the
/// fields of its line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Totals {
    pub(super) acars: [u64; 2],
    pub(super) orbcomm: [u64; 3],
    pub(super) apt: [u64; 1],
    pub(super) lrpt: [u64; 6],
    pub(super) sstv: [u64; 6],
    pub(super) wefax: [u64; 2],
    pub(super) audio: [u64; 7],
}

pub(super) struct Log {
    /// The start of the period. `None` before the first block that is logged.
    since: Option<Instant>,
    told: Totals,
    /// When each part last ended, in the order of [`Part`].
    ended: [Option<Instant>; ALL.len()],
    writes: RateLimit,
}

impl Log {
    pub(super) const fn new() -> Self {
        Self {
            since: None,
            told: Totals {
                acars: [0; 2],
                orbcomm: [0; 3],
                apt: [0; 1],
                lrpt: [0; 6],
                sstv: [0; 6],
                wefax: [0; 2],
                audio: [0; 7],
            },
            ended: [None; ALL.len()],
            writes: RateLimit::per_window(MAX_WRITE_LINES),
        }
    }

    /// Write what `part` has counted since its last line, if anything.
    pub(super) fn report(
        &mut self,
        part: Part,
        totals: &Totals,
        now: Instant,
        reason: Option<&'static str>,
    ) {
        let ended = &mut self.ended[part as usize];
        let period = Period {
            ms: self.since.max(*ended).map_or(0, |since| millis(now, since)),
            reason,
        };
        if reason.is_some() {
            *ended = Some(now);
        }
        let told = &mut self.told;
        match part {
            Part::Acars => untold(&mut told.acars, totals.acars, |new| period.acars(new)),
            Part::Orbcomm => untold(&mut told.orbcomm, totals.orbcomm, |new| period.orbcomm(new)),
            Part::Apt => untold(&mut told.apt, totals.apt, |new| period.apt(new)),
            Part::Lrpt => untold(&mut told.lrpt, totals.lrpt, |new| period.lrpt(new)),
            Part::Sstv => untold(&mut told.sstv, totals.sstv, |new| period.sstv(new)),
            Part::Wefax => untold(&mut told.wefax, totals.wefax, |new| period.wefax(new)),
            Part::Audio => untold(&mut told.audio, totals.audio, |new| period.audio(new)),
        }
    }

    /// The counters that go with the decoder or the sink start at zero again.
    pub(super) fn forget(&mut self, part: Part) {
        let told = &mut self.told;
        match part {
            Part::Acars => told.acars[0] = 0,
            Part::Orbcomm => told.orbcomm = [0; 3],
            Part::Lrpt => told.lrpt = [0; 6],
            Part::Sstv => told.sstv = [0; 6],
            Part::Audio => told.audio[..3].fill(0),
            Part::Apt | Part::Wefax => {}
        }
    }
}

/// Call before each block. Writes the sums of a period that is over. What was
/// counted while nobody listened is in none.
pub(super) fn tick(state: &mut DspState) {
    if !enabled() {
        state.diag.activity.since = None;
        state.diag.activity.writes.forget();
        return;
    }
    let now = (state.clock)();
    let since = state.diag.activity.since;
    if since.is_some_and(|at| now.saturating_duration_since(at) < HEALTH_SUMMARY_INTERVAL) {
        return;
    }
    let totals = totals(state);
    let log = &mut state.diag.activity;
    if since.is_some() {
        for part in ALL {
            log.report(part, &totals, now, None);
        }
    } else {
        log.told = totals;
    }
    log.since = Some(now);
}

/// Call before the counters of `part` start at zero again.
pub(super) fn ended(state: &mut DspState, part: Part, reason: &'static str) {
    if enabled() && state.diag.activity.since.is_some() {
        let totals = totals(state);
        let now = (state.clock)();
        let log = &mut state.diag.activity;
        log.report(part, &totals, now, Some(reason));
    }
    state.diag.activity.forget(part);
}

/// The `reason` of a decoder that ends with the source.
pub(super) fn with_source(ended: Ended) -> &'static str {
    match ended {
        Ended::SourceSwitch => SOURCE_SWITCH,
        _ => SOURCE_STOPPED,
    }
}

/// Call before the image decoders are reset.
pub(super) fn images_ended(state: &mut DspState, reason: &'static str) {
    for part in [Part::Apt, Part::Lrpt, Part::Sstv, Part::Wefax] {
        ended(state, part, reason);
    }
}

/// The sink refused a block, and the next one can succeed. That can come
/// with every block.
pub(super) fn write_failed(state: &mut DspState, error: &SinkError) {
    if enabled()
        && let Some(suppressed) = state.diag.activity.writes.admit((state.clock)())
    {
        tracing::debug!(target: diag::AUDIO, cause = %error, suppressed, "audio write failed");
    }
}

/// The engine took the audio away from the transcription.
pub(super) fn transcription_stopped(reason: &'static str) {
    tracing::debug!(target: diag::AUDIO, reason, "transcription stopped");
}

fn enabled() -> bool {
    tracing::enabled!(target: diag::DECODE, tracing::Level::DEBUG)
        || tracing::enabled!(target: diag::AUDIO, tracing::Level::DEBUG)
}

/// Hand what is new in `now` to `write`, if anything is.
fn untold<const N: usize>(told: &mut [u64; N], now: [u64; N], write: impl FnOnce([u64; N])) {
    let new = std::array::from_fn(|i| now[i].saturating_sub(told[i]));
    *told = now;
    if new != [0; N] {
        write(new);
    }
}

fn totals(state: &DspState) -> Totals {
    let sstv = &state.sstv.pass_stats;
    Totals {
        acars: [
            state
                .acars
                .bank
                .as_ref()
                .map_or(0, |bank| messages(bank.channels())),
            state.acars.outputs.drop_count(),
        ],
        orbcomm: state
            .orbcomm
            .bank
            .as_ref()
            .map_or([0; 3], |bank| packets(&bank.stats())),
        apt: [state.apt.clear_lines],
        lrpt: state.lrpt.decoder.as_ref().map_or([0; 6], |decoder| {
            frames(decoder.lines_pushed(), &decoder.fec_stats())
        }),
        sstv: [
            sstv.vis_count.into(),
            sstv.vis_fallback_count.into(),
            sstv.sync_start_count.into(),
            sstv.lines_decoded,
            sstv.image_complete_count.into(),
            sstv.noise_images_dropped.into(),
        ],
        wefax: [state.wefax.lines, state.wefax.charts],
        audio: sound(
            state.sink.slot.losses(),
            &state.transcription,
            &state.audio_tap,
        ),
    }
}

/// What the audio path counts, in the order of its fields.
pub(super) fn sound(losses: Losses, heard: &transcription::State, tap: &audio::Tap) -> [u64; 7] {
    [
        losses.overrun_samples,
        losses.silence_samples,
        losses.silence_gaps,
        heard.blocks_sent,
        heard.blocks_dropped,
        tap.blocks_sent,
        tap.blocks_dropped,
    ]
}

/// The messages of all ACARS channels.
pub(super) fn messages(channels: &[sdr_acars::ChannelStats]) -> u64 {
    channels.iter().map(|one| u64::from(one.msg_count)).sum()
}

/// The good, repaired and lost packets of all Orbcomm channels.
pub(super) fn packets(channels: &[sdr_orbcomm::ChannelStats]) -> [u64; 3] {
    channels.iter().fold([0; 3], |sum, channel| {
        [
            sum[0] + channel.packets_ok,
            sum[1] + channel.repaired,
            sum[2] + channel.checksum_fail,
        ]
    })
}

/// What the LRPT decoder counts, in the order of its fields.
pub(super) fn frames(lines: u64, fec: &FecStats) -> [u64; 6] {
    [
        lines,
        fec.cadus_decoded,
        fec.cadus_failed,
        fec.rotation_locks,
        fec.rotation_rehunts,
        fec.sync_timeouts,
    ]
}

/// The part that all summaries have.
struct Period {
    ms: u64,
    reason: Option<&'static str>,
}

impl Period {
    fn acars(&self, [messages, outputs_dropped]: [u64; 2]) {
        tracing::debug!(
            target: diag::DECODE,
            decoder = "acars",
            period_ms = self.ms,
            messages,
            outputs_dropped,
            reason = self.reason,
            "decoder summary"
        );
    }

    fn orbcomm(&self, [packets, repaired, checksum_failed]: [u64; 3]) {
        tracing::debug!(
            target: diag::DECODE,
            decoder = "orbcomm",
            period_ms = self.ms,
            packets,
            repaired,
            checksum_failed,
            reason = self.reason,
            "decoder summary"
        );
    }

    fn apt(&self, [clear_lines]: [u64; 1]) {
        tracing::debug!(
            target: diag::DECODE,
            decoder = "apt",
            period_ms = self.ms,
            clear_lines,
            reason = self.reason,
            "decoder summary"
        );
    }

    fn lrpt(&self, counts: [u64; 6]) {
        let [lines, decoded, failed, locks, rehunts, timeouts] = counts;
        tracing::debug!(
            target: diag::DECODE,
            decoder = "lrpt",
            period_ms = self.ms,
            lines,
            frames_decoded = decoded,
            frames_failed = failed,
            rotation_locks = locks,
            rotation_rehunts = rehunts,
            sync_timeouts = timeouts,
            reason = self.reason,
            "decoder summary"
        );
    }

    fn sstv(&self, counts: [u64; 6]) {
        let [
            headers,
            fallback_starts,
            sync_starts,
            lines,
            images,
            noise_images,
        ] = counts;
        tracing::debug!(
            target: diag::DECODE,
            decoder = "sstv",
            period_ms = self.ms,
            headers,
            fallback_starts,
            sync_starts,
            lines,
            images,
            noise_images,
            reason = self.reason,
            "decoder summary"
        );
    }

    fn wefax(&self, [lines, charts]: [u64; 2]) {
        tracing::debug!(
            target: diag::DECODE,
            decoder = "wefax",
            period_ms = self.ms,
            lines,
            charts,
            reason = self.reason,
            "decoder summary"
        );
    }

    fn audio(&self, counts: [u64; 7]) {
        let [overrun, silence, gaps, heard, unheard, tapped, untapped] = counts;
        tracing::debug!(
            target: diag::AUDIO,
            period_ms = self.ms,
            overrun_samples = overrun,
            silence_samples = silence,
            silence_gaps = gaps,
            transcript_blocks = heard,
            transcript_dropped = unheard,
            tap_blocks = tapped,
            tap_dropped = untapped,
            reason = self.reason,
            "audio summary"
        );
    }
}
