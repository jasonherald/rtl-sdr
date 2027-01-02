//! The quiet level of each channel of the sequential scanner, carried from
//! one visit to the next for auto-squelch (#1246).
//!
//! A hop stores what the gate knows of the channel it leaves and gives the
//! gate what is known of the next one. Everything that scales the signal
//! empties the table, but leaves the gate as it is: a call that is being
//! heard goes on. While the receiver controls its gain by itself, nothing is
//! remembered, and each hop settles.

use std::time::Duration;

use sdr_dsp::noise::ChannelLevel;
use sdr_scanner::quiet_levels::{LevelKey, QuietLevels};
use sdr_scanner::{DEFAULT_DWELL_MS, SETTLE_MS};

use super::log::{self, Emptied};
use crate::controller::{DspState, SourceType, bias};
use crate::messages::AgcType;

/// The DC blocker learns the offset of what it hears, which is the carrier of
/// a strong call. After its end the filter needs this long to forget 65 dB.
const DC_FADE: Duration = millis(150);

#[derive(Default)]
pub(in crate::controller) struct Memory {
    table: QuietLevels,
    visit: Option<Visit>,
    /// What the levels in the table were learned with.
    settings: Option<Settings>,
}

/// The channel that the scanner is on, if its level can be stored. The gate
/// has the rules for a visit for as long as this is here.
struct Visit {
    key: LevelKey,
    /// The source samples from before the tune that are still to come.
    queued: Duration,
    /// How much longer an open gate tells of the channel before. Zero on a
    /// receiver without a queue.
    doubtful: Duration,
    /// Stay until they have passed, as they fill a whole visit.
    wait: bool,
}

/// The settings of a running receiver that move the level of a quiet
/// channel. The software AGC, the FM IF noise reduction and the FFT are not
/// among them: they come after the squelch, or beside it.
#[derive(Clone, Copy, PartialEq)]
struct Settings {
    sample_rate: f64,
    converter_offset_hz: f64,
    rtl: RtlSettings,
    /// The linearity step, and whether the Airspy's own AGC is on.
    airspy_gain: (u8, bool),
    antenna_power: Option<bool>,
    /// The scanner tunes the channel to where the receiver's DC spike is.
    dc_blocking: bool,
    iq_correction: bool,
    noise_blanker: Option<f32>,
    /// Gives the user a way to start over.
    auto_squelch: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct RtlSettings {
    gain_tenths_db: i32,
    gain_index: Option<u32>,
    tuner_agc: bool,
    digital_agc: bool,
    direct_sampling: i32,
    offset_tuning: bool,
}

impl Settings {
    fn of(state: &DspState) -> Self {
        let airspy = state.gain.airspy;
        Self {
            sample_rate: state.sample_rate,
            converter_offset_hz: state.converter_offset_hz,
            rtl: RtlSettings {
                gain_tenths_db: state.rtl.tuner_gain_tenths_db,
                gain_index: state.rtl.tuner_gain_index,
                tuner_agc: state.rtl.tuner_agc_auto,
                digital_agc: state.rtl.agc_enabled,
                direct_sampling: state.rtl.direct_sampling_mode,
                offset_tuning: state.rtl.offset_tuning_enabled,
            },
            airspy_gain: (airspy.step, airspy.agc == AgcType::Hardware),
            antenna_power: bias::antenna_power(state),
            dc_blocking: state.conditioning.dc_blocking,
            iq_correction: state.conditioning.iq_correction,
            noise_blanker: state.radio.nb_preference(),
            auto_squelch: state.radio.auto_squelch_preference(),
        }
    }

    /// The name of a setting that is not as it was `before`.
    fn first_change(&self, before: &Self) -> Option<&'static str> {
        let (rtl, was) = (&self.rtl, &before.rtl);
        let gain = (rtl.gain_tenths_db, rtl.gain_index);
        let same = [
            (
                "sample_rate",
                self.sample_rate.to_bits() == before.sample_rate.to_bits(),
            ),
            (
                "converter_offset",
                self.converter_offset_hz.to_bits() == before.converter_offset_hz.to_bits(),
            ),
            ("gain", gain == (was.gain_tenths_db, was.gain_index)),
            ("tuner_agc", rtl.tuner_agc == was.tuner_agc),
            ("rtl_agc", rtl.digital_agc == was.digital_agc),
            (
                "direct_sampling",
                rtl.direct_sampling == was.direct_sampling,
            ),
            ("offset_tuning", rtl.offset_tuning == was.offset_tuning),
            ("gain", self.airspy_gain.0 == before.airspy_gain.0),
            ("tuner_agc", self.airspy_gain.1 == before.airspy_gain.1),
            ("antenna_power", self.antenna_power == before.antenna_power),
            ("dc_blocking", self.dc_blocking == before.dc_blocking),
            ("iq_correction", self.iq_correction == before.iq_correction),
            ("noise_blanker", self.noise_blanker == before.noise_blanker),
            ("auto_squelch", self.auto_squelch == before.auto_squelch),
        ];
        let changed = same.iter().find(|(_, same)| !same);
        changed.map(|(name, _)| *name)
    }
}

/// Forget all levels, as the receiver is another one or is set up in another
/// way. What the gate learns in the rest of this visit is a mix of both, so
/// it is not stored either. `reason` is for the log.
pub(in crate::controller) fn clear(state: &mut DspState, reason: impl FnOnce() -> Emptied) {
    log::levels_emptied(state, state.scan.levels.table.len(), None, reason);
    state.scan.levels.table.clear();
    end_visit(state);
}

/// See whether a command has changed something that the levels depend on.
/// Settings are compared, and not commands, as the UI sends some of them
/// again without a change.
pub(in crate::controller) fn after_command(state: &mut DspState) {
    let settings = Settings::of(state);
    if state.scan.levels.settings != Some(settings) {
        let before = state.scan.levels.settings;
        clear(state, || {
            Emptied::Setting(before.and_then(|before| settings.first_change(&before)))
        });
        state.scan.levels.settings = Some(settings);
    }
    // The gate listens beside the channel now.
    if state.channel.vfo_offset != 0.0 {
        end_visit(state);
    }
}

/// Let the gate go on as if the channel was chosen by hand.
fn end_visit(state: &mut DspState) -> Option<(LevelKey, ChannelLevel)> {
    let visit = state.scan.levels.visit.take()?;
    let level = state.radio.if_chain_mut().end_visit()?;
    Some((visit.key, level))
}

/// Store what was learned of the channel that the scanner leaves. Call it
/// before anything of the next one is applied.
pub(super) fn leave(state: &mut DspState) {
    if let Some((key, level)) = end_visit(state) {
        let forgotten = state.scan.levels.table.remember(key, level);
        let freq_hz = Some(key.frequency_hz());
        log::levels_emptied(state, forgotten, freq_hz, || Emptied::BackgroundRose);
    }
}

/// Whether the receiver in use controls its gain by itself. After a strong
/// call the noise is then low for a moment, and the level from that time would
/// open the gate on static.
pub(in crate::controller) fn has_agc(state: &DspState) -> bool {
    match state.source_type {
        SourceType::Airspy => state.gain.airspy.agc == AgcType::Hardware,
        SourceType::RtlSdr | SourceType::RtlTcp => {
            state.rtl.tuner_agc_auto || state.rtl.agc_enabled
        }
        SourceType::Network | SourceType::File => false,
    }
}

/// Give the gate what is known of the channel that a hop has just tuned.
pub(super) fn land(state: &mut DspState, freq_hz: u64) {
    if !state.radio.if_chain().auto_squelch_enabled() || has_agc(state) {
        return;
    }
    let (mode, bandwidth) = (state.radio.current_mode(), state.channel.bandwidth);
    let key = LevelKey::new(freq_hz, mode, bandwidth);
    let queued = time_of(state, queued_samples(state));
    // The filters take a moment to forget the old samples.
    let old_samples = queued + millis(SETTLE_MS);
    let level = state.scan.levels.table.get(&key);
    state.radio.if_chain_mut().begin_visit(level, old_samples);
    let shortest = millis(SETTLE_MS + dwell_ms(state, freq_hz));
    let has_queue = !queued.is_zero();
    // The block with the last old samples is not learned from.
    let block = u32::try_from(state.bufs.iq.len()).unwrap_or(u32::MAX);
    let least_new = ChannelLevel::SHORTEST_READING + time_of(state, block);
    state.scan.levels.visit = Some(Visit {
        key,
        queued,
        doubtful: if has_queue {
            old_samples
        } else {
            Duration::ZERO
        },
        wait: has_queue && old_samples + least_new > shortest,
    });
}

const fn millis(ms: u32) -> Duration {
    Duration::from_millis(ms as u64)
}

/// How long the source takes for `samples`.
fn time_of(state: &DspState, samples: u32) -> Duration {
    Duration::try_from_secs_f64(f64::from(samples) / state.sample_rate).unwrap_or_default()
}

fn dwell_ms(state: &DspState, freq_hz: u64) -> u32 {
    let channels = state.scan.channels.iter();
    channels
        .filter(|channel| channel.key.frequency_hz == freq_hz)
        .map(|channel| channel.dwell_ms)
        .min()
        .unwrap_or(DEFAULT_DWELL_MS)
}

/// How many samples from before a tune can still come from the receiver. An
/// Airspy starts a new stream with each tune. An RTL-SDR goes on, and hands
/// over whole USB transfers: half a second of IQ each at 250 kS/s. The network
/// between an `rtl_tcp` server and its client adds a delay that is not known.
fn queued_samples(state: &DspState) -> u32 {
    match state.source_type {
        SourceType::RtlSdr | SourceType::RtlTcp => sdr_source_rtlsdr::PAIRS_PER_TRANSFER,
        _ => 0,
    }
}

/// Count a block of source samples that the gate has measured. If the samples
/// from before the tune end with the gate open, they were a call on the
/// channel before, and the DC blocker keeps the gate open for a while.
pub(super) fn tick(state: &mut DspState, iq_count: usize) {
    let block = time_of(state, u32::try_from(iq_count).unwrap_or(u32::MAX));
    let gate = state.radio.if_chain();
    let open = gate.squelch_ready() && gate.squelch_open();
    let Some(visit) = &mut state.scan.levels.visit else {
        return;
    };
    visit.doubtful = visit.doubtful.saturating_sub(block);
    if !visit.queued.is_zero() {
        visit.queued = visit.queued.saturating_sub(block);
        if visit.queued.is_zero() && open {
            visit.doubtful = DC_FADE;
        }
    }
}

/// Whether the scanner has to wait for a decision on this channel, though the
/// gate has one: `open`. The scanner's budget for checks bounds the wait.
pub(super) fn undecided(state: &DspState, open: bool) -> bool {
    let visit = state.scan.levels.visit.as_ref();
    visit.is_some_and(|visit| !visit.doubtful.is_zero() && (open || visit.wait))
}

#[cfg(test)]
impl Memory {
    pub(in crate::controller) fn nfm_level_db(&self, freq_hz: u64, bandwidth: f64) -> Option<f32> {
        let key = LevelKey::new(freq_hz, sdr_types::DemodMode::Nfm, bandwidth);
        self.table.get(&key).map(ChannelLevel::level_db)
    }

    pub(in crate::controller) fn known_channels(&self) -> usize {
        self.table.len()
    }
}
