//! Meteor-M LRPT post-demod decoder (epic #469).
//!
//! Stages 2-4 of the LRPT receive pipeline; stage 1 (QPSK demod)
//! lives in [`sdr_dsp::lrpt`].
//!
//! Layers shipped in this crate:
//!
//! - [`fec`] — Viterbi rate-1/2 + frame sync + de-randomize +
//!   Reed-Solomon (RS lands in PR 3; this PR ships the first three).
//!
//! Stage 3 (CCSDS framing, [`ccsds`]) and stage 4 (image
//! assembly, [`image`]) ship in subsequent PRs.
//!
//! Pure data crate — no DSP (those live in [`sdr_dsp::lrpt`]),
//! no GTK (UI lives in `sdr-ui`). Each layer's public surface is a
//! small struct with a `process` / `step` / `push` method matching
//! the project-wide DSP convention; internals stay private.
//!
//! Reference codebases (read-only, not linked):
//! `original/medet/`, `original/meteordemod/`, `original/SatDump/`.

#![forbid(unsafe_code)]

pub mod ccsds;
pub mod fec;
pub mod image;

use crate::ccsds::{Demux, ImagePacket};
use crate::fec::FecChain;
use crate::image::{ImageAssembler, JpegDecoder, MCUS_PER_LINE, fill_dqt};
use sdr_dsp::lrpt::LrptMode;

/// Modulation and differential precoding for an LRPT downlink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LrptDownlink {
    /// IQ demodulator mode.
    pub mode: LrptMode,
    /// Apply differential decoding before frame synchronization.
    pub differential: bool,
}

impl LrptDownlink {
    /// Manual reception and IQ replay follow the M2-3 and M2-4 catalog
    /// entries. Explicit profiles remain available for other captures.
    pub const METEOR_M2: Self = Self::new(LrptMode::Oqpsk, true);

    #[must_use]
    pub const fn new(mode: LrptMode, differential: bool) -> Self {
        Self { mode, differential }
    }
}

/// MCUs encoded per Meteor LRPT image packet. Per medet's
/// `mcu_per_packet`. Drives the per-packet decode loop and the
/// row-group denominator below.
const MCUS_PER_PACKET: u16 = 14;

/// Packets per Meteor LRPT scan-line group (3 imaging channels ×
/// 14 packets each + 1 onboard-time packet = 43). Used as the
/// row-index denominator: `mcu_row = (pkt - first_pkt) / 43`.
/// Per medet's `progress_image`.
const PACKETS_PER_ROW_GROUP: i32 = 43;

/// Modulus for the 14-bit CCSDS packet sequence counter.
/// `2^14 = 16384` — the counter wraps back to 0 after this value,
/// so anchor counts are walked back by this amount on detection
/// of a non-monotonic step.
const SEQUENCE_COUNT_MODULUS: i32 = 1 << 14;

/// Minimum backward delta that distinguishes a real
/// `SEQUENCE_COUNT_MODULUS` wraparound from a small reordering
/// or a corrupted sequence-count byte. Set to half the modulus:
/// any backward step ≥ 8192 must be a wrap (the next packet
/// can't legitimately be that far behind), while a smaller
/// reversal is more likely a glitch the wrap fix would massively
/// over-correct. Per CR round 7 — the prior unconditional
/// `pkt < last` walked `first_pkt` back 16384 on any reversal,
/// shifting later MCU placements hundreds of rows.
const WRAP_MIN_BACKWARD_DELTA: i32 = SEQUENCE_COUNT_MODULUS / 2;

/// Meteor AVHRR image APIDs (channels 1–6 map to 64–69). Anything else
/// on the imaging VC is telemetry or a miscorrection and must not get a
/// channel decoder (two 64 K-entry JPEG LUTs) or a viewer entry (#728).
const IMAGE_APIDS: std::ops::RangeInclusive<u16> = 64..=69;

/// Upper bound on MCU rows per pass (~20 min at one row group per
/// second). Corrupt sequence counts cannot grow a channel buffer past
/// `MAX_MCU_ROWS_PER_PASS · 8 · 1568` bytes (~15 MB) (#728).
const MAX_MCU_ROWS_PER_PASS: usize = 1_200;

/// A forward jump in a channel's sequence count larger than this is
/// treated like a wrap: provisional until the next packet lands within
/// [`CORROBORATION_WINDOW_PACKETS`] of it. Real fades lose packets, but
/// a lone miscorrected count (`last + 9000`) must not allocate 1600
/// blank rows and then make the next good packet look like a wrap.
const MAX_FORWARD_GAP_PACKETS: i32 = 8 * PACKETS_PER_ROW_GROUP;

/// How close the packet after a provisional discontinuity must be for
/// the discontinuity to be believed (two row groups).
const CORROBORATION_WINDOW_PACKETS: i32 = 2 * PACKETS_PER_ROW_GROUP;

/// Wrap count saturates here: `8 · 16384 / 43` ≈ 3048 rows, already
/// past [`MAX_MCU_ROWS_PER_PASS`], so every further packet is rejected
/// by the row bound regardless, and `wraps · SEQUENCE_COUNT_MODULUS`
/// can never overflow `i32` (CR on PR #803).
const MAX_WRAPS_PER_PASS: i32 = 8;

/// Does `pkt` corroborate `pending` — land within the window after it?
fn corroborates(pending: &PendingJump, last: i32, pkt: i32) -> bool {
    // A lone high count just before the modulus must not turn normal
    // low counts into a phantom wrap.
    if (pkt < pending.strip.pkt || pending.before_wrap.is_some()) && pkt >= last {
        return false;
    }
    let advance = (pkt - pending.strip.pkt).rem_euclid(SEQUENCE_COUNT_MODULUS);
    (1..=CORROBORATION_WINDOW_PACKETS).contains(&advance)
}

/// Row-group index for a non-negative anchor-relative packet position,
/// or `None` beyond [`MAX_MCU_ROWS_PER_PASS`].
fn bounded_mcu_row(apid: u16, row_pkt: i32) -> Option<usize> {
    let mcu_row = usize::try_from(row_pkt / PACKETS_PER_ROW_GROUP).ok()?;
    if mcu_row >= MAX_MCU_ROWS_PER_PASS {
        tracing::trace!("dropping packet beyond the row bound on APID {apid}: row {mcu_row}");
        return None;
    }
    Some(mcu_row)
}

/// Position of a channel's 14-packet segment within the 43-packet
/// row group, in packets (per medet `progress_image`): APID 64 leads,
/// 65 follows one segment later, 66 / 68 two segments later.
fn channel_group_offset(apid: u16) -> i32 {
    match apid {
        65 => i32::from(MCUS_PER_PACKET),
        66 | 68 => i32::from(2 * MCUS_PER_PACKET),
        _ => 0,
    }
}

/// CCSDS secondary-header length in bytes for Meteor image MPDUs:
/// an 8-byte on-board timestamp (`day[2] + ms[4] + us[2]`) that
/// sits between the 6-byte CCSDS primary header and the AVHRR MCU
/// segment. The demux already strips the primary header, so each
/// image packet's `payload` *starts* with this timestamp — the
/// AVHRR header (and the JPEG stream) begin
/// [`MPDU_TIME_HEADER_LEN`] bytes in.
///
/// Missing this offset is catastrophic: `payload[0]` is then the
/// timestamp's day byte (constant across a pass), so every MCU
/// lands in the same image column and the JPEG stream is read 8
/// bytes early (pure garbage). Per dbdexter `protocol/mpdu.h`
/// (`Mpdu.data = { Timestamp time; McuSegment mcu; }`).
const MPDU_TIME_HEADER_LEN: usize = 8;

/// AVHRR MCU-segment header length in bytes: 1 byte MCU id +
/// 2 bytes `scan_hdr` + 3 bytes `segment_hdr` (the last of which
/// is the quality byte). The JPEG-coded MCU stream begins
/// immediately after, i.e. at payload offset
/// [`MPDU_TIME_HEADER_LEN`] + [`IMAGE_PACKET_HEADER_LEN`].
/// Per dbdexter `protocol/mcu.h` (`AVHRR` struct).
const IMAGE_PACKET_HEADER_LEN: usize = 6;

/// APID of the on-board-time / housekeeping packet. Carries no
/// MCU stream; dropped on entry to `consume_packet`.
/// Test-only: it is outside [`IMAGE_APIDS`], which is the production gate.
#[cfg(test)]
const APID_ONBOARD_TIME: u16 = 70;

/// Per-channel JPEG-decode + image-assembly state. The DC
/// predictor is per-channel because CCSDS MCU streams are
/// independent across APIDs.
struct ChannelDecoder {
    jpeg: JpegDecoder,
    /// Last raw 14-bit sequence count seen on this channel — for
    /// wrap detection.
    last_pkt: Option<i32>,
    /// Number of sequence-count wraps observed on this channel; the
    /// unwrapped count is `pkt + wraps · SEQUENCE_COUNT_MODULUS` and
    /// is what the row index is computed from, against the
    /// pipeline-wide anchor (#726).
    wraps: i32,
    /// A sequence-count discontinuity (wrap or large forward jump)
    /// seen on the previous packet, awaiting corroboration (#728).
    pending: Option<PendingJump>,
}

/// Hold one provisional strip, plus the preceding high strip only for
/// an ambiguous counter wrap after a long fade. JPEG predictors restart
/// for each packet, so replaying blocks cannot perturb the decoder.
struct PendingJump {
    before_wrap: Option<Box<Strip>>,
    strip: Box<Strip>,
    wrap: bool,
}

struct Strip {
    pkt: i32,
    first: u16,
    blocks: [crate::image::Block8x8; MCUS_PER_PACKET as usize],
    count: usize,
}

impl ChannelDecoder {
    fn decode(
        &mut self,
        packet: &ImagePacket,
        first: u16,
        quality: u8,
        bytes: &[u8],
    ) -> Option<Strip> {
        let mut strip = Strip {
            pkt: i32::from(packet.sequence_count),
            first,
            blocks: [[[0; crate::image::MCU_SIDE]; crate::image::MCU_SIDE];
                MCUS_PER_PACKET as usize],
            count: 0,
        };
        self.jpeg.reset_dc();
        let dqt = fill_dqt(quality);
        let mut offset = 0;
        // The final strip may be truncated. Preserve complete leading
        // MCUs, and never use an empty strip to establish row zero.
        for block in strip
            .blocks
            .iter_mut()
            .take(MCUS_PER_LINE.saturating_sub(usize::from(first)))
        {
            let Ok(decoded) = self.jpeg.decode_mcu(bytes, &mut offset, &dqt) else {
                tracing::trace!(
                    apid = packet.apid,
                    pkt = strip.pkt,
                    count = strip.count,
                    "incomplete JPEG strip"
                );
                break;
            };
            *block = decoded;
            strip.count += 1;
        }
        (strip.count > 0).then_some(strip)
    }
}

impl ChannelDecoder {
    fn new() -> Self {
        Self {
            jpeg: JpegDecoder::new(),
            last_pkt: None,
            wraps: 0,
            pending: None,
        }
    }
}

/// Top-level LRPT decoder pipeline. Consumes whole VCDUs (post-RS
/// 892-byte buffers from the FEC stage) and accumulates imagery
/// into the per-channel image assembler.
///
/// Callers pull imagery out via [`Self::assembler`] (live snapshot):
/// the app's `LrptDecoder` harvests scan lines into the shared
/// viewer image and the UI writes its own PNGs at LOS, while the
/// replay CLI saves per-channel / composite PNGs through
/// [`crate::image::save_channel`] / [`crate::image::save_composite`].
pub struct LrptPipeline {
    fec: FecChain,
    demux: Demux,
    decoders: std::collections::HashMap<u16, ChannelDecoder>,
    assembler: ImageAssembler,
    /// Row-0 anchor shared by every channel: the unwrapped sequence
    /// count of the first segment-start packet (`mcu_id == 0`) seen,
    /// minus that channel's in-group offset. medet (`met_jpg.pas`)
    /// and `MeteorDemod` keep one such anchor and refuse to set it from
    /// a mid-segment packet; anchoring per channel on whatever packet
    /// came first sheared rows and misregistered the RGB composite
    /// (#726).
    anchor: Option<i32>,
}

impl Default for LrptPipeline {
    fn default() -> Self {
        Self::new()
    }
}

impl LrptPipeline {
    #[must_use]
    pub fn new() -> Self {
        Self::new_with_differential(false)
    }

    /// Build a pipeline, choosing whether the downlink is
    /// differentially precoded. Both Meteor-M2-3 and M2-4 use
    /// differential decoding in the satellite catalog.
    #[must_use]
    pub fn new_with_differential(differential: bool) -> Self {
        Self {
            fec: FecChain::new_with_differential(differential),
            demux: Demux::new(),
            decoders: std::collections::HashMap::new(),
            assembler: ImageAssembler::new(),
            anchor: None,
        }
    }

    /// Snapshot the FEC chain's decode statistics (rotation locks,
    /// CADUs decoded / failed). For diagnostics + status reporting.
    #[must_use]
    pub fn fec_stats(&self) -> crate::fec::FecStats {
        self.fec.stats()
    }

    /// Whether the FEC chain runs the differential pre-decoder
    /// (see [`Self::new_with_differential`]).
    #[must_use]
    pub fn is_differential(&self) -> bool {
        self.fec.is_differential()
    }

    /// Push one soft-symbol pair from the QPSK demod through the
    /// full FEC chain. When the chain emits a complete VCDU
    /// (Viterbi → ASM sync → derand → RS-decode), it's
    /// immediately routed through demux + image assembly.
    /// Caller-friendly: one call per demod output, no buffering
    /// required at the call site.
    pub fn push_symbol(&mut self, soft: [i8; 2]) {
        if let Some(vcdu) = self.fec.push_symbol(soft) {
            self.push_vcdu(&vcdu);
        }
    }

    /// Push one [`VCDU_TOTAL_LEN`]-byte VCDU. Drives demux →
    /// per-channel JPEG decode → image-assembler placement.
    /// Public so the [`crate::fec::FecChain`] CLI replay path
    /// (and tests with synthetic VCDUs) can skip the FEC stage
    /// entirely.
    pub fn push_vcdu(&mut self, vcdu_bytes: &[u8]) {
        for packet in self.demux.push(vcdu_bytes) {
            self.consume_packet(&packet);
        }
    }

    /// Resolve the MCU row an image packet belongs to, or `None` when
    /// the packet precedes the shared anchor and must be dropped.
    /// Handles per-channel sequence-count wrap tracking and the
    /// segment-start anchoring rule (#726).
    fn mcu_row_for(&mut self, apid: u16, pkt: i32, mcu_id: u16) -> Option<usize> {
        let decoder = self.decoders.get_mut(&apid)?;
        let offset = channel_group_offset(apid);
        let first_on_channel = decoder.last_pkt.is_none();
        let unwrapped = pkt + decoder.wraps * SEQUENCE_COUNT_MODULUS;

        // Anchor only on a segment-start packet (`mcu_id == 0`), as
        // medet and `MeteorDemod` do. A mid-segment first packet would
        // put row 0 at the wrong count and shear every later row's
        // leading MCUs up by one MCU row; drop such packets until a
        // segment start arrives (#726).
        if self.anchor.is_none() {
            if mcu_id != 0 {
                tracing::trace!(
                    "dropping pre-anchor mid-segment packet on APID {apid} (mcu_id {mcu_id})",
                );
                return None;
            }
            self.anchor = Some(unwrapped - offset);
        }
        let anchor = self.anchor?;
        let mut row_pkt = unwrapped - offset - anchor;
        // A channel first seen after the counter wrapped (relative to
        // the anchor) has no wrap of its own to count yet: resolve it
        // onto the anchor's cycle. Only a wrap-sized deficit counts —
        // a packet from just before the anchor (previous row group)
        // is simply pre-anchor and is dropped below (CR on PR #802).
        if first_on_channel && row_pkt <= -WRAP_MIN_BACKWARD_DELTA {
            decoder.wraps = (decoder.wraps + 1).min(MAX_WRAPS_PER_PASS);
            row_pkt += SEQUENCE_COUNT_MODULUS;
        }
        // Pre-anchor packets are dropped, not clamped onto row 0, and
        // do not move the channel's position (#728).
        if row_pkt < 0 {
            tracing::trace!("dropping pre-anchor packet on APID {apid}: anchor={anchor} pkt={pkt}");
            return None;
        }
        // `consume_strip` has committed this packet's wrap / jump
        // state, so the position must follow even when the row bound
        // rejects it — a frozen `last_pkt` would turn every later
        // packet into a phantom wrap (CR on PR #803).
        decoder.last_pkt = Some(pkt);
        bounded_mcu_row(apid, row_pkt)
    }

    /// Decode one image packet: parse the per-MCU header bytes,
    /// run the JPEG decoder for each MCU in the packet, and
    /// place each decoded block in the channel buffer.
    ///
    /// Image-packet payload layout (after the demux strips the
    /// 6-byte CCSDS primary header): an 8-byte MPDU timestamp
    /// secondary header ([`MPDU_TIME_HEADER_LEN`]), then the 6-byte
    /// AVHRR MCU-segment header ([`IMAGE_PACKET_HEADER_LEN`]: MCU id,
    /// scan headers, quality byte), then the JPEG-coded MCU stream.
    fn consume_packet(&mut self, packet: &ImagePacket) {
        // [`APID_ONBOARD_TIME`] (70) is outside the image range.
        if !IMAGE_APIDS.contains(&packet.apid) {
            return;
        }
        // Meteor image packets always carry the 8-byte on-board
        // timestamp secondary header, so the header flag is a validity
        // gate: a clear flag is a miscorrected header bit, and reading
        // the AVHRR header from offset 0 would place 14 garbage MCUs
        // at the timestamp's day byte (#729, CR on PR #803).
        if !packet.has_secondary_header {
            tracing::trace!(
                "dropping image packet without a secondary header on APID {apid}",
                apid = packet.apid,
            );
            return;
        }
        // Skip the timestamp to reach the AVHRR MCU segment. Without
        // this, `payload[0]` is the timestamp's (near-constant) day
        // byte, pinning every MCU to one column and shifting the JPEG
        // stream 8 bytes early into garbage.
        if packet.payload.len() < MPDU_TIME_HEADER_LEN + IMAGE_PACKET_HEADER_LEN {
            return;
        }
        let avhrr = &packet.payload[MPDU_TIME_HEADER_LEN..];
        let mcu_id = u16::from(avhrr[0]);
        if usize::from(mcu_id) >= MCUS_PER_LINE {
            return;
        }
        // bytes 1-2 = scan_hdr, bytes 3-5 = segment_hdr (byte 5 of
        // the AVHRR header = segment_hdr[2] = the quality factor).
        let quality = avhrr[5];
        // A zero quality factor would divide by zero in the
        // hyperbolic dequant rule; dbdexter's `avhrr_decode` skips
        // the packet outright in that case, so do the same.
        if quality == 0 {
            return;
        }
        let jpeg_bytes = &avhrr[IMAGE_PACKET_HEADER_LEN..];

        let decoder = self
            .decoders
            .entry(packet.apid)
            .or_insert_with(ChannelDecoder::new);
        let Some(strip) = decoder.decode(packet, mcu_id, quality, jpeg_bytes) else {
            return;
        };
        self.consume_strip(packet.apid, strip);
    }

    /// Only a usable strip can confirm a discontinuity. Once confirmed,
    /// place the buffered packets in order, each with its own row and column.
    fn consume_strip(&mut self, apid: u16, strip: Strip) {
        let Some(decoder) = self.decoders.get_mut(&apid) else {
            return;
        };
        if let Some(last) = decoder.last_pkt {
            let wrap = last - strip.pkt >= WRAP_MIN_BACKWARD_DELTA;
            let jump = strip.pkt - last > MAX_FORWARD_GAP_PACKETS;
            match decoder.pending.take() {
                Some(pending) if corroborates(&pending, last, strip.pkt) => {
                    // A long fade can span the modulus without making
                    // the new count half a cycle behind the last good one.
                    // Wait for one more low count before committing.
                    if strip.pkt < pending.strip.pkt && !wrap {
                        decoder.pending = Some(PendingJump {
                            before_wrap: Some(pending.strip),
                            strip: Box::new(strip),
                            wrap: true,
                        });
                        return;
                    }
                    self.confirm_jump(apid, &pending, strip.pkt);
                }
                _ if wrap || jump => {
                    decoder.pending = Some(PendingJump {
                        before_wrap: None,
                        strip: Box::new(strip),
                        wrap,
                    });
                    return;
                }
                _ => {}
            }
        }
        self.place_strip(apid, &strip);
    }

    fn confirm_jump(&mut self, apid: u16, pending: &PendingJump, pkt: i32) {
        if let Some(high) = &pending.before_wrap {
            self.place_strip(apid, high);
        }
        if pending.wrap {
            self.advance_wrap(apid);
        }
        self.place_strip(apid, &pending.strip);
        if pkt < pending.strip.pkt {
            self.advance_wrap(apid);
        }
    }

    fn advance_wrap(&mut self, apid: u16) {
        if let Some(channel) = self.decoders.get_mut(&apid) {
            channel.wraps = (channel.wraps + 1).min(MAX_WRAPS_PER_PASS);
        }
    }

    fn place_strip(&mut self, apid: u16, strip: &Strip) {
        let Some(row) = self.mcu_row_for(apid, strip.pkt, strip.first) else {
            return;
        };
        for (i, block) in strip.blocks[..strip.count].iter().enumerate() {
            self.assembler
                .place_mcu(apid, row, usize::from(strip.first) + i, block);
        }
    }

    /// Borrow the image assembler — used by the live viewer to
    /// pull updated scan lines, and at LOS to save PNGs.
    #[must_use]
    pub fn assembler(&self) -> &ImageAssembler {
        &self.assembler
    }

    /// Mutable access to the image assembler — for harvest tests
    /// and tools that place blocks directly.
    pub fn assembler_mut(&mut self) -> &mut ImageAssembler {
        &mut self.assembler
    }

    /// Reset the pipeline (clear all state). Called between
    /// passes when the recorder fires `RestoreTune`.
    pub fn reset(&mut self) {
        self.anchor = None;
        self.fec.reset();
        self.demux = Demux::new();
        self.decoders.clear();
        self.assembler.clear();
    }
}

#[cfg(test)]
mod tests;
