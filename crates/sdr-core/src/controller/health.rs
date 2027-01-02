//! The receiver's health in the log while it plays: a summary at a fixed
//! interval, a line at once when a level jumps, and one at the stop if
//! something is still untold.
//!
//! Every block that reaches the squelch or a scan is measured, and the
//! levels are looked at once in each measuring period:
//!
//! - A new center ends the period early, with the blocks from before. A new
//!   offset of the channel does not: the raw IQ is the same.
//! - After a stall the period is given up, and a new one starts with the
//!   block that came. Only the peak of the old one is kept.
//! - A shorter gap in the stream does not end it, and the mean is taken
//!   across the gap. It shows as lost pairs where the source counts them
//!   (Airspy and `rtl_tcp`), and as a new `stream_segment` on a local
//!   RTL-SDR, where a fresh tune changes that marker too. The other sources
//!   show nothing.
//!
//! No jump is told from one center to another for the wideband levels. A
//! source can keep samples in its queue across a tune, so the first look
//! after it can hold some of the center before, under the new `center_hz`.
//! That look is therefore no reference for the wideband levels, but its
//! values do count for the peak and the range. A longer queue, or the delay
//! of `rtl_tcp` over a slow link, can carry such samples past the first
//! look, and then a jump can be told that is only the retune.
//!
//! For the two levels of the squelch, `measured_db` and `threshold_db`, every
//! new `freq_hz` is another channel, also one that is a few hertz away.
//! Doppler tracking makes such a step up to four times a second. If one of
//! these levels jumps between a step and the next look, that is neither told
//! nor counted.
//!
//! To trace a change of the receiver during a scan, compare the range of
//! one summary with that of the next.
//!
//! What the values are:
//!
//! - `freq_hz` is the tuned channel, or the center of the window that a
//!   cluster scan or a range search listens to. `center_hz` is the center
//!   that the receiver is tuned to.
//! - `from_db` and `to_db` are the level that `moved` names, at its
//!   reference and now. Those of `wideband_peak` are peaks of single
//!   periods.
//! - `wideband_db` is the mean of the last period. In the line of a stop it
//!   can be of an unfinished one.
//! - `wideband_min_db` and `wideband_max_db` are the lowest and the highest
//!   of these means since the last summary, whatever the center. Only a
//!   summary and a stop have them.
//! - `wideband_peak_db` is the loudest block: in a jump line since the last
//!   line, whatever the reason of that was, and in a summary and a stop
//!   since the last summary, as the range. If the center was another one
//!   then, `peak_center_hz` is that center.
//! - `suppressed` is the number of jumps over the limit since the last line
//!   that counted them, whatever the channel. They get no line later. A
//!   jump line counts those of its own kind, which is the two wideband
//!   levels or the two of the squelch. A summary and a stop count both
//!   kinds. If both levels of a kind jump in one look, the line names the
//!   first, and the second is not counted.
//! - All others are as they were at the last block, also in the line of a
//!   stop: pairs that are lost during the stop are not in it.
//!
//! What a line does not say:
//!
//! - `wideband_db` and `wideband_peak_db` are 10·log10 of the mean power of
//!   the raw IQ, before the front end removes its DC offset. `measured_db`
//!   is the squelch's own measure, 20·log10 of the mean amplitude in the
//!   channel, of the last block only. They are not on one scale: do not
//!   subtract one from the other.
//! - A line needs a block of IQ that the front end took. No lines while
//!   playing can mean that the source has stalled, or that the front end
//!   fails on every block.
//! - The times are those of the processing. A file is read as fast as it can
//!   be, so there they are not times in the signal.
//! - The gain is what the engine set last, not what the tuner reports. A
//!   `gain_db`, `gain_index` or `gain_step` that an open receiver refused as
//!   not possible is not here. One that did not arrive can be, and so can
//!   one that failed at the open, and a `gain_mode` or `rtl_agc` of an
//!   RTL-SDR that failed in any way: those are stored before they are sent.
//! - `gain_mode` is about the tuner alone. `manual` says that its own AGC is
//!   off. The two other stages that can change the level have their own
//!   fields: `rtl_agc` for the digital AGC of the RTL2832, and
//!   `software_agc` for the one between squelch and demodulator, which acts
//!   on neither `wideband_db` nor `measured_db`. In direct sampling the
//!   tuner is not in the signal path, and `gain_mode` does not show that.

use super::{DspState, SourceType, cluster};
use crate::messages::{AgcType, IqLoss};
use sdr_dsp::noise::PowerSquelchDiagnostic;
use sdr_pipeline::source_manager::IqLossSnapshot;
use sdr_types::Complex;
use sdr_types::diag::{self, HEALTH_STALL, HealthLevels, HealthLine, HealthLog, hundredths};
use std::time::Instant;

/// A block of fewer pairs, as a network source can give, does not count for
/// the peak: the level of its noise alone varies by 0.4 dB and more.
pub(super) const MIN_PEAK_PAIRS: usize = 128;

/// Decibels in a factor of ten in power.
const DB_PER_DECADE: f32 = 10.0;

/// The RTL-SDR's unit of gain.
const TENTHS_PER_DB: f64 = 10.0;

/// What was measured and not yet told, and when the next line is due.
#[derive(Default)]
pub(super) struct State {
    log: HealthLog,
    /// The blocks of the period that runs.
    pub(super) wideband: Wideband,
    /// When the last block came, and what else was known then.
    last: Option<(Instant, Context)>,
    /// The mean of the last period that ended.
    mean_db: Option<f32>,
    /// The loudest block since the last line, and since the last summary.
    peak: Option<Peak>,
    summary_peak: Option<Peak>,
    /// Whether a block came after the last line.
    untold: bool,
}

#[derive(Clone, Copy)]
struct Peak {
    db: f32,
    center_hz: f64,
}

/// Call with each block in `state.bufs.iq`, once the squelch has seen it.
/// Nothing is computed unless a listener wants the line.
pub(super) fn observe(
    state: &mut DspState,
    iq_count: usize,
    loss: Option<IqLossSnapshot>,
    segment: Option<u64>,
) {
    if !state.running {
        return;
    }
    if !tracing::enabled!(target: diag::HEALTH, tracing::Level::DEBUG) {
        // The levels of now are no reference for the time that somebody
        // listens again.
        if state.health.last.is_some() {
            state.health = State::default();
        }
        return;
    }
    let context = Context::of(state, loss, segment);
    let now = (state.clock)();
    let health = &mut state.health;
    health.divide(&context, now);
    health.wideband.add(&state.bufs.iq[..iq_count]);
    health.untold = true;
    if health.log.is_due(now) {
        health.look(&context, now);
    }
    health.last = Some((now, context));
}

/// Call when the source stops, before anything is tuned back.
pub(super) fn stop(state: &mut DspState) {
    let mut health = std::mem::take(&mut state.health);
    let Some((_, context)) = &health.last else {
        return;
    };
    let (mean_db, peak_db) = health.wideband.levels();
    let peak = louder(health.summary_peak, peak_db, context.center_hz);
    if let Some(line) = health.log.stop(health.untold, mean_db) {
        context.write(line, mean_db.or(health.mean_db), peak);
    }
}

impl State {
    /// Ends the running period if the block that has come does not belong
    /// to it. Takes what was known at the last block: `observe` puts the
    /// new block in its place.
    fn divide(&mut self, next: &Context, now: Instant) {
        let Some((at, was)) = self.last.take() else {
            return;
        };
        let was_hz = was.center_hz;
        let new_center = was_hz.to_bits() != next.center_hz.to_bits();
        let new_channel = was.freq_hz.to_bits() != next.freq_hz.to_bits();
        if now.saturating_duration_since(at) > HEALTH_STALL {
            let (_, peak_db) = std::mem::take(&mut self.wideband).levels();
            self.peak = louder(self.peak, peak_db, was_hz);
            self.summary_peak = louder(self.summary_peak, peak_db, was_hz);
            self.log.restart(now);
        } else if new_center {
            self.look(&was, now);
        }
        if new_center {
            self.log.center_changed();
            self.mean_db = None;
        }
        if new_channel {
            self.log.channel_changed();
        }
    }

    /// Ends the running period and writes the lines that are due, with what
    /// was known at its last block.
    fn look(&mut self, context: &Context, now: Instant) {
        if self.wideband.blocks == 0 {
            return self.log.restart(now);
        }
        let (mean_db, peak_db) = std::mem::take(&mut self.wideband).levels();
        self.mean_db = mean_db;
        self.peak = louder(self.peak, peak_db, context.center_hz);
        self.summary_peak = louder(self.summary_peak, peak_db, context.center_hz);
        let levels = HealthLevels {
            wideband_db: mean_db,
            wideband_peak_db: peak_db,
            measured_db: context.channel.measured_db,
            threshold_db: context.channel.threshold_db,
        };
        let lines = self.log.observe(levels, now);
        let [wideband, channel, summary] = lines;
        for line in [wideband, channel].into_iter().flatten() {
            context.write(line, mean_db, self.peak);
        }
        if let Some(line) = summary {
            context.write(line, mean_db, self.summary_peak.take());
        }
        if lines.iter().any(Option::is_some) {
            self.peak = None;
            self.untold = false;
        }
    }
}

/// The louder of a peak and a new one, which was heard around `center_hz`.
fn louder(peak: Option<Peak>, db: Option<f32>, center_hz: f64) -> Option<Peak> {
    let new = db.map(|db| Peak { db, center_hz });
    match (peak, new) {
        (Some(peak), Some(new)) if peak.db >= new.db => Some(peak),
        (peak, new) => new.or(peak),
    }
}

/// The power of the raw IQ of the blocks of one period.
#[derive(Default)]
pub(super) struct Wideband {
    /// The mean power of each block times its pairs, and those pairs.
    energy: f32,
    pairs: f32,
    /// The mean power of the loudest block.
    peak: Option<f32>,
    /// All blocks, also those that had no level.
    pub(super) blocks: u32,
}

impl Wideband {
    /// Measures one block. A block with a sample that is not finite is left
    /// out.
    pub(super) fn add(&mut self, block: &[Complex]) {
        self.blocks = self.blocks.saturating_add(1);
        let Some((power, pairs)) = mean_power(block) else {
            return;
        };
        self.energy += power * pairs;
        self.pairs += pairs;
        if block.len() >= MIN_PEAK_PAIRS {
            self.peak = Some(self.peak.map_or(power, |peak| peak.max(power)));
        }
    }

    /// The mean of all blocks and the loudest one, in dBFS, where a tone of
    /// amplitude 1 has 0 dB. `None` where no block counted, and where huge
    /// samples have a sum that is not finite.
    pub(super) fn levels(&self) -> (Option<f32>, Option<f32>) {
        let db = |power: f32| DB_PER_DECADE * power.max(f32::MIN_POSITIVE).log10();
        let mean = (self.pairs > 0.0).then(|| db(self.energy / self.pairs));
        (mean.and_then(finite), self.peak.map(db).and_then(finite))
    }
}

/// The mean power of the pairs, and how many they are. Every pair is
/// measured: a slice at a fixed step would be blind to a pattern that
/// repeats in that step. Each pair adds its share, so huge samples that are
/// finite have a finite mean. `None` for no pairs, and for more than a
/// `u16` counts, which no read has.
fn mean_power(pairs: &[Complex]) -> Option<(f32, f32)> {
    let count = u16::try_from(pairs.len()).ok().filter(|count| *count > 0)?;
    let count = f32::from(count);
    let share = count.recip();
    let power = |pair: &Complex| (pair.re * pair.re + pair.im * pair.im) * share;
    let mean: f32 = pairs.iter().map(power).sum();
    mean.is_finite().then_some((mean, count))
}

/// A level, unless it is no number that a line can say.
fn finite(db: f32) -> Option<f32> {
    db.is_finite().then_some(db)
}

/// What the power squelch of the main radio made of the last block, as its
/// gate line has it. A value that does not exist is `None`.
#[derive(Default)]
pub(super) struct Channel {
    mode: Option<&'static str>,
    /// Without a squelch no block is measured.
    pub(super) measured_db: Option<f32>,
    /// None is in force while an auto-squelch settles.
    pub(super) threshold_db: Option<f32>,
    pub(super) noise_floor_db: Option<f32>,
    /// Whether the software AGC follows the squelch.
    software_agc: Option<bool>,
}

impl Channel {
    pub(super) fn of(state: &DspState) -> Self {
        // A cluster scan or a range search does not feed the main radio.
        if state.scan.cluster.is_some() {
            return Self::default();
        }
        let chain = state.radio.if_chain();
        let idle = Self {
            mode: Some(chain.squelch_mode_name()),
            software_agc: Some(chain.software_agc_enabled()),
            ..Self::default()
        };
        if !chain.squelch_active() {
            return idle;
        }
        Self {
            mode: idle.mode,
            software_agc: idle.software_agc,
            ..Self::levels(&chain.squelch_diagnostic())
        }
    }

    /// The levels alone, of a squelch that has measured a block.
    pub(super) fn levels(gate: &PowerSquelchDiagnostic) -> Self {
        Self {
            measured_db: finite(gate.last_measured_db),
            threshold_db: finite(gate.last_threshold_db),
            noise_floor_db: finite(gate.noise_floor_db).filter(|_| gate.auto_squelch),
            ..Self::default()
        }
    }
}

/// The gain as the engine set it last, in the one unit it was chosen in.
#[derive(Default)]
pub(super) struct Gain {
    pub(super) mode: Option<&'static str>,
    pub(super) db: Option<f64>,
    /// A place in the RTL-SDR tuner's table of gains.
    pub(super) index: Option<u32>,
    /// A step of the Airspy's linearity gain, which is not in decibels.
    pub(super) step: Option<u8>,
}

impl Gain {
    pub(super) fn of(state: &DspState) -> Self {
        let rtl = &state.rtl;
        let airspy = state.gain.airspy;
        let hardware = match state.source_type {
            SourceType::File | SourceType::Network => return Self::default(),
            SourceType::Airspy => airspy.agc == AgcType::Hardware,
            SourceType::RtlSdr | SourceType::RtlTcp => rtl.tuner_agc_auto,
        };
        if hardware {
            return Self {
                mode: Some("hardware_agc"),
                ..Self::default()
            };
        }
        let mode = Some("manual");
        if state.source_type == SourceType::Airspy {
            return Self {
                mode,
                step: Some(airspy.step),
                ..Self::default()
            };
        }
        // An index replaces the decibels until those are set again.
        let tenths = rtl.tuner_gain_index.is_none();
        Self {
            mode,
            db: tenths.then(|| f64::from(rtl.tuner_gain_tenths_db) / TENTHS_PER_DB),
            index: rtl.tuner_gain_index,
            step: None,
        }
    }
}

/// Whether the digital AGC of the RTL2832 is on, for a receiver with one.
fn rtl_agc(state: &DspState) -> Option<bool> {
    let has_one = matches!(state.source_type, SourceType::RtlSdr | SourceType::RtlTcp);
    has_one.then_some(state.rtl.agc_enabled)
}

/// The scan that has the receiver, if one does.
fn scan_name(state: &DspState) -> Option<&'static str> {
    if cluster::range_active(state) {
        Some("range_search")
    } else if state.scan.cluster.is_some() {
        Some("cluster")
    } else {
        state.scan.scanner.is_enabled().then_some("sequential")
    }
}

/// What a line says beside the wideband levels, as it was at one block.
struct Context {
    /// The tuned channel and the center, in whole hertz.
    freq_hz: f64,
    center_hz: f64,
    scan: Option<&'static str>,
    channel: Channel,
    gain: Gain,
    rtl_agc: Option<bool>,
    /// Totals of this session, as the UI has them.
    lost: Option<IqLoss>,
    /// Changes at a fresh tune and after a possible gap.
    segment: Option<u64>,
}

impl Context {
    fn of(state: &DspState, loss: Option<IqLossSnapshot>, segment: Option<u64>) -> Self {
        // A cluster scan or a range search does not use the VFO.
        let offset_hz = if state.scan.cluster.is_some() {
            0.0
        } else {
            state.channel.vfo_offset
        };
        Self {
            freq_hz: (state.center_freq + offset_hz).round(),
            center_hz: state.center_freq.round(),
            scan: scan_name(state),
            channel: Channel::of(state),
            gain: Gain::of(state),
            rtl_agc: rtl_agc(state),
            lost: state.iq_loss.total(loss),
            segment,
        }
    }

    fn write(&self, line: HealthLine, wideband_db: Option<f32>, peak: Option<Peak>) {
        let elsewhere = peak.filter(|peak| peak.center_hz.to_bits() != self.center_hz.to_bits());
        tracing::debug!(
            target: diag::HEALTH,
            reason = line.reason,
            moved = line.moved,
            from_db = line.from_db.map(hundredths),
            to_db = line.to_db.map(hundredths),
            freq_hz = %whole(self.freq_hz),
            center_hz = %whole(self.center_hz),
            scan = self.scan,
            wideband_db = wideband_db.map(hundredths),
            wideband_min_db = line.wideband_min_db.map(hundredths),
            wideband_max_db = line.wideband_max_db.map(hundredths),
            wideband_peak_db = peak.map(|peak| hundredths(peak.db)),
            peak_center_hz = elsewhere.map(|peak| tracing::field::display(whole(peak.center_hz))),
            mode = self.channel.mode,
            measured_db = self.channel.measured_db.map(hundredths),
            threshold_db = self.channel.threshold_db.map(hundredths),
            noise_floor_db = self.channel.noise_floor_db.map(hundredths),
            gain_mode = self.gain.mode,
            gain_db = self.gain.db,
            gain_index = self.gain.index,
            gain_step = self.gain.step,
            rtl_agc = self.rtl_agc,
            software_agc = self.channel.software_agc,
            lost_driver_pairs = self.lost.map(|pairs| pairs.driver),
            lost_bridge_pairs = self.lost.map(|pairs| pairs.bridge),
            stream_segment = self.segment,
            suppressed = line.suppressed,
            "receiver health"
        );
    }
}

/// A frequency in whole hertz, without the `.0` of a float.
pub(super) fn whole(hz: f64) -> String {
    format!("{hz:.0}")
}
