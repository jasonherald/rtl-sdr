//! The receive path of one channel: its filter, and a radio of its own.

use super::{
    AUDIO_RATE, ClusterConfig, ClusterDetector, ClusterSquelch, DetectorError, ReceiveError,
};
use crate::ScannerChannel;
use crate::quiet_levels::{LevelKey, QuietLevels};
use sdr_dsp::channel::RxVfo;
use sdr_radio::{RadioModule, af_chain::CtcssMode};
use sdr_types::{Complex, DemodMode, Stereo};
use std::time::Duration;

const RESAMPLER_MARGIN: usize = 16;

/// The filters of a new path start empty, so its first samples are too low to
/// learn from. This is the time for the narrowest channel, of 1 kHz. Without
/// it, a few short checks of such a channel would read as a fall.
const FILTERS_FILL: Duration = Duration::from_millis(80);

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub(super) fn output_len(n: usize, out_rate: f64, in_rate: f64) -> usize {
    (n as f64 * out_rate / in_rate).ceil() as usize + RESAMPLER_MARGIN
}

pub(super) struct Path {
    pub(super) index: usize,
    vfo: RxVfo,
    pub(super) radio: RadioModule,
    pub(super) baseband: Vec<Complex>,
    key: LevelKey,
    /// Auto-squelch started with the level from before the call.
    pub(super) remembered: bool,
}

impl Path {
    pub(super) fn new(
        index: usize,
        ch: &ScannerChannel,
        center_hz: u64,
        detector: &ClusterDetector,
        config: ClusterConfig,
    ) -> Result<Self, ReceiveError> {
        // Subtract before conversion for RF precision.
        let delta = i128::from(ch.frequency_hz()) - i128::from(center_hz);
        let offset =
            i32::try_from(delta).map_err(|_| DetectorError::UnsupportedChannel { index })?;
        let mut radio = RadioModule::new(AUDIO_RATE)?;
        radio.set_mode(DemodMode::Nfm)?;
        let rate = detector.sample_rate_hz;
        let if_rate = radio.demod_config().if_sample_rate;
        radio.set_input_sample_rate(if_rate)?;
        radio.set_bandwidth(ch.bandwidth);
        match config.squelch {
            ClusterSquelch::Disabled => radio.set_squelch_enabled(false),
            ClusterSquelch::Manual(level) => {
                radio.set_squelch(level);
                radio.set_squelch_enabled(true);
            }
            ClusterSquelch::Auto(_) => radio.set_auto_squelch_enabled(true),
        }
        radio.set_software_agc_enabled(config.software_agc);
        radio.set_high_pass_enabled(config.high_pass);
        radio.set_deemp_mode(config.deemphasis)?;
        if let Some(hz) = config.notch_hz {
            radio.set_notch_frequency(hz);
            radio.set_notch_enabled(true);
        }
        radio.set_ctcss_threshold(config.ctcss_threshold)?;
        radio.set_ctcss_mode(ch.ctcss.unwrap_or(CtcssMode::Off))?;
        radio.set_voice_squelch_mode(ch.voice_squelch.unwrap_or(config.device_voice))?;
        Ok(Self {
            index,
            vfo: RxVfo::new(rate, if_rate, ch.bandwidth, f64::from(offset))?,
            radio,
            baseband: vec![Complex::default(); output_len(detector.stride, if_rate, rate)],
            key: LevelKey::of(ch),
            remembered: false,
        })
    }

    /// Take the channel up with what `levels` know of it. Call it before the
    /// first samples. Without a level, auto-squelch settles.
    pub(super) fn begin_visit(&mut self, levels: &QuietLevels) {
        let gate = self.radio.if_chain_mut();
        gate.begin_visit(levels.get(&self.key), FILTERS_FILL);
        self.remembered = gate.squelch_ready();
    }

    /// Let `levels` have what the squelch has learned. A level that only
    /// settled is of the call itself, and not worth keeping. But if it was
    /// corrected, the signal may never end, and would hold each visit again.
    /// Should it end after all, the level falls with the first quiet looks.
    pub(super) fn end_visit(&mut self, levels: &mut QuietLevels) {
        let learned = self.radio.if_chain_mut().end_visit();
        if let Some(level) = learned.filter(|level| self.remembered || level.was_corrected()) {
            levels.remember(self.key, level);
        }
    }

    #[allow(clippy::cast_precision_loss, reason = "one bounded NFM IF interval")]
    pub(super) fn process(
        &mut self,
        iq: &[Complex],
        audio: &mut [Stereo],
    ) -> Result<(usize, f32), ReceiveError> {
        let n = self.vfo.process(iq, &mut self.baseband)?;
        if n == 0 {
            return Ok((0, 0.0));
        }
        let power = self.baseband[..n]
            .iter()
            .map(|s| s.re.mul_add(s.re, s.im * s.im))
            .sum::<f32>()
            / n as f32;
        let count = self.radio.process(&self.baseband[..n], audio)?;
        let gate = self.radio.if_chain();
        if gate.squelch_ready() && !gate.squelch_open() {
            self.radio.af_chain_mut().reset_squelch_history();
        }
        Ok((count, power))
    }
}
