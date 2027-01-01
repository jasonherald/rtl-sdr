//! WEFAX (radiofax) demodulator.
//!
//! WEFAX is transmitted as an FM-subcarrier signal riding on an
//! upper-sideband channel: the fax modulator drives a 1500-2300 Hz
//! audio subcarrier whose instantaneous frequency encodes pixel
//! brightness (black = 1500 Hz, white = 2300 Hz), and that
//! subcarrier is what actually gets demodulated into the fax
//! image by the (later) decode tap. At the SSB-demod layer this
//! is just USB — the same `SsbDemod(Usb)` primitive `usb.rs`
//! uses — so this module delegates to it rather than
//! reimplementing SSB math.
//!
//! Unlike plain USB, the passband is locked: the fax subcarrier
//! occupies a fixed, known slice of the audio band and letting
//! the user drag the channel filter would clip the 1500-2300 Hz
//! tones the decoder depends on. Mirrors the `bandwidth_locked`
//! pattern in `lrpt.rs`.

use sdr_dsp::channel::FrequencyXlator;
use sdr_dsp::demod::{SsbDemod, SsbMode};
use sdr_dsp::loops::Agc;
use sdr_dsp::wefax::SUBCARRIER_CENTER_HZ;
use sdr_types::{Complex, DspError, Stereo};

use super::{
    DemodConfig, Demodulator, SSB_AGC_ATTACK, SSB_AGC_DECAY, SSB_AGC_INIT_GAIN, SSB_AGC_MAX_GAIN,
    SSB_AGC_MAX_OUTPUT, SSB_AGC_SET_POINT, VfoReference,
};

/// Default (and only, since the passband is locked) channel
/// bandwidth for WEFAX (Hz). Wide enough to comfortably pass the
/// 1500-2300 Hz fax subcarrier band with margin on both edges.
const WEFAX_DEFAULT_BANDWIDTH: f64 = 2_400.0;

/// Default frequency snap interval for WEFAX (Hz). Matches the
/// USB convention — fax stations are tuned/published on round
/// dial frequencies.
const WEFAX_SNAP_INTERVAL: f64 = 100.0;

/// Pre-translation applied to the IF so tuning to the **published** fax
/// frequency lands the subcarrier center at the decoder's expected
/// [`SUBCARRIER_CENTER_HZ`] (1900 Hz), rather than requiring the operator
/// to hand-tune the dial-offset convention (issue #911).
///
/// The published/assigned fax frequency is the subcarrier center in RF,
/// so tuning to it places the subcarrier at IF DC (0 Hz). `SsbDemod(Usb)`
/// then translates by `+bandwidth/2` (= `WEFAX_DEFAULT_BANDWIDTH/2` =
/// 1200 Hz), which alone would leave the subcarrier at 1200 Hz AF — 700 Hz
/// short of the decoder's 1900 Hz. This extra `+700 Hz` pre-shift closes
/// that gap: IF DC → +700 (here) → +1900 (after the SSB translation). Any
/// residual station/tuning error within a few hundred Hz is absorbed by
/// the decoder's AFC.
const WEFAX_SUBCARRIER_OFFSET: f64 = SUBCARRIER_CENTER_HZ - WEFAX_DEFAULT_BANDWIDTH / 2.0;

/// WEFAX (radiofax) demodulator. A USB demod (`SsbDemod(Usb)`)
/// with a locked passband sized to the fax subcarrier band.
pub struct WefaxDemodulator {
    /// Pre-translates the IF by [`WEFAX_SUBCARRIER_OFFSET`] so the
    /// published-frequency subcarrier lands at 1900 Hz AF (#911).
    xlator: FrequencyXlator,
    xlator_buf: Vec<Complex>,
    demod: SsbDemod,
    agc: Agc,
    config: DemodConfig,
    mono_buf: Vec<f32>,
    agc_buf: Vec<f32>,
}

impl WefaxDemodulator {
    /// Use the receiver's audio clock directly (#923). Both Airspy R2
    /// rates decimate to 78,125 Hz before resampling to 48 kHz. At a
    /// 24 kHz IF the extra division by two left 39,062.5 Hz, rounded
    /// to 39,063 by the resampler, losing 12.8 ppm over the whole chart.
    pub const SAMPLE_RATE_HZ: u32 = 48_000;

    /// Create a new WEFAX demodulator.
    ///
    /// # Errors
    ///
    /// Returns `DspError` if the underlying SSB demod cannot be created.
    pub fn new() -> Result<Self, DspError> {
        let rate = f64::from(Self::SAMPLE_RATE_HZ);
        let demod = SsbDemod::new(SsbMode::Usb, WEFAX_DEFAULT_BANDWIDTH, rate)?;
        let agc = Agc::new(
            SSB_AGC_SET_POINT,
            SSB_AGC_ATTACK,
            SSB_AGC_DECAY,
            SSB_AGC_MAX_GAIN,
            SSB_AGC_MAX_OUTPUT,
            SSB_AGC_INIT_GAIN,
        )?;
        let config = DemodConfig {
            if_sample_rate: rate,
            af_sample_rate: rate,
            default_bandwidth: WEFAX_DEFAULT_BANDWIDTH,
            min_bandwidth: WEFAX_DEFAULT_BANDWIDTH,
            max_bandwidth: WEFAX_DEFAULT_BANDWIDTH,
            bandwidth_locked: true,
            default_snap_interval: WEFAX_SNAP_INTERVAL,
            vfo_reference: VfoReference::Lower,
            deemp_allowed: false,
            if_agc_allowed: true,
            fm_if_nr_allowed: false,
            nb_allowed: true,
            high_pass_allowed: false,
            squelch_allowed: false,
            carrier_expected: false,
        };
        let xlator = FrequencyXlator::from_hz(WEFAX_SUBCARRIER_OFFSET, rate);
        Ok(Self {
            xlator,
            xlator_buf: Vec::new(),
            demod,
            agc,
            config,
            mono_buf: Vec::new(),
            agc_buf: Vec::new(),
        })
    }
}

impl Demodulator for WefaxDemodulator {
    fn process(&mut self, input: &[Complex], output: &mut [Stereo]) -> Result<usize, DspError> {
        if output.len() < input.len() {
            return Err(DspError::BufferTooSmall {
                need: input.len(),
                got: output.len(),
            });
        }
        // Shift the IF so the published-frequency subcarrier (at IF DC)
        // reaches the decoder's 1900 Hz center after the SSB demod (#911).
        self.xlator_buf.resize(input.len(), Complex::default());
        let shifted = self.xlator.process(input, &mut self.xlator_buf)?;
        self.mono_buf.resize(shifted, 0.0);
        let count = self
            .demod
            .process(&self.xlator_buf[..shifted], &mut self.mono_buf)?;
        super::process_with_agc_to_stereo(
            &mut self.agc,
            &self.mono_buf[..count],
            &mut self.agc_buf,
            &mut output[..count],
        )
    }

    fn set_bandwidth(&mut self, _bw: f64) {
        // Bandwidth is locked in WEFAX mode — the fax subcarrier
        // band is fixed, so there's nothing sensible for the user
        // to tune here (mirrors LRPT's no-op).
    }

    fn config(&self) -> &DemodConfig {
        &self.config
    }

    fn name(&self) -> &'static str {
        "WEFAX"
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::float_cmp
)]
mod tests {
    use super::*;

    #[test]
    fn wefax_mode_uses_locked_usb_passband() {
        let demod = WefaxDemodulator::new().unwrap();
        let cfg = demod.config();
        assert_eq!(cfg.if_sample_rate, 48_000.0);
        assert_eq!(cfg.af_sample_rate, cfg.if_sample_rate);
        assert!(cfg.bandwidth_locked);
        assert_eq!(cfg.vfo_reference, VfoReference::Lower);
        // Locked passband must comfortably pass the 1500-2300 Hz
        // fax subcarrier band on both edges.
        assert!(cfg.default_bandwidth > 2_300.0);
    }

    #[test]
    fn airspy_wefax_if_keeps_exact_time_across_uneven_blocks() {
        use sdr_dsp::multirate::RationalResampler;

        // Start after 16x decimation at 2.5 MS/s or 64x at 10 MS/s.
        // Four seconds end on both clocks' boundaries. The old 24 kHz
        // IF produced 95,999 samples here instead of 96,000.
        const INPUT_HZ: usize = 156_250;
        const SECONDS: usize = 4;
        let demod = WefaxDemodulator::new().unwrap();
        let rate = demod.config().if_sample_rate;
        let mut resampler = RationalResampler::new(INPUT_HZ as f64, rate).unwrap();
        let block = vec![Complex::default(); 4_093];
        let mut out = vec![Complex::default(); block.len()];
        let mut remaining = SECONDS * INPUT_HZ;
        let mut produced = 0;
        while remaining > 0 {
            let count = remaining.min(block.len());
            produced += resampler.process(&block[..count], &mut out).unwrap();
            remaining -= count;
        }
        assert_eq!(produced, SECONDS * rate as usize);
    }

    #[test]
    fn wefax_set_bandwidth_is_no_op() {
        let mut demod = WefaxDemodulator::new().unwrap();
        let before = demod.config().default_bandwidth;
        demod.set_bandwidth(5_000.0);
        assert_eq!(demod.config().default_bandwidth, before);
    }

    #[test]
    fn wefax_process_produces_audio() {
        const AUDIO_PROBE_SAMPLES: usize = 1_000;
        const AUDIO_SETTLE_SAMPLES: usize = 100;
        const MIN_AUDIO_PEAK: f32 = 0.3;

        let mut demod = WefaxDemodulator::new().unwrap();
        // A tone at the tuned frequency (IF DC) — the published-frequency
        // case, which the +700 Hz offset maps to the 1900 Hz AF center
        // (in-passband). A 1900 Hz IF tone would map to 3800 Hz AF, outside
        // the locked 2400 Hz passband, so DC is the right probe.
        let input = vec![Complex::new(1.0, 0.0); AUDIO_PROBE_SAMPLES];
        let mut output = vec![Stereo::default(); AUDIO_PROBE_SAMPLES];
        let count = demod.process(&input, &mut output).unwrap();
        assert_eq!(count, AUDIO_PROBE_SAMPLES);
        let peak = output[AUDIO_SETTLE_SAMPLES..]
            .iter()
            .map(|s| s.l.abs())
            .fold(0.0_f32, f32::max);
        assert!(
            peak > MIN_AUDIO_PEAK,
            "WEFAX should produce audio, peak = {peak}"
        );
    }

    /// Estimate the dominant frequency of a real AF buffer by counting
    /// zero crossings. Adequate for a clean single tone.
    fn dominant_hz(af: &[f32], rate: f64) -> f64 {
        let crossings = af
            .windows(2)
            .filter(|w| (w[0] <= 0.0 && w[1] > 0.0) || (w[0] >= 0.0 && w[1] < 0.0))
            .count();
        // full cycles = crossings / 2
        (crossings as f64 / 2.0) / (af.len() as f64 / rate)
    }

    #[test]
    fn subcarrier_at_published_freq_lands_at_1900hz() {
        // The published/assigned fax frequency = the subcarrier CENTER in
        // RF, so tuning to it puts the subcarrier at the IF DC (0 Hz). The
        // decoder expects that center at SUBCARRIER_CENTER_HZ (1900 Hz), so
        // the demod MUST map IF DC -> 1900 Hz AF. (Issue #911.)
        // One second of samples, dropping the leading AGC/filter settling.
        let samples = WefaxDemodulator::SAMPLE_RATE_HZ as usize;
        let settle = samples / 12; // ~2000 samples
        let tolerance_hz = 120.0;
        let mut demod = WefaxDemodulator::new().unwrap();
        // A DC complex input = a tone sitting exactly at the tuned freq.
        let input = vec![Complex::new(1.0, 0.0); samples];
        let mut output = vec![Stereo::default(); samples];
        let count = demod.process(&input, &mut output).unwrap();
        let af: Vec<f32> = output[settle..count].iter().map(|s| s.l).collect();
        let hz = dominant_hz(&af, f64::from(WefaxDemodulator::SAMPLE_RATE_HZ));
        assert!(
            (hz - SUBCARRIER_CENTER_HZ).abs() < tolerance_hz,
            "IF-DC (published freq) must land at ~{SUBCARRIER_CENTER_HZ} Hz AF, got {hz:.0} Hz"
        );
    }
}
