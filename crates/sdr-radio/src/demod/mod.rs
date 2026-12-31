//! Demodulator trait and implementations for all radio modes.
//!
//! Each demodulator converts complex IF samples into stereo audio samples.
//! The demod mode determines the IF sample rate, bandwidth range, and
//! which DSP primitives are used internally.

mod am;
mod cw;
mod dsb;
mod lrpt;
mod lsb;
mod nfm;
mod raw;
mod usb;
mod wefax;
mod wfm;

// Shared AGC profile for SSB modes (USB, LSB, DSB).
// Centralized here so all three modes stay in sync when retuning.

/// AGC set point (target output amplitude) for SSB modes.
pub(crate) const SSB_AGC_SET_POINT: f32 = 1.0;
/// AGC attack coefficient for SSB modes — matches C++ SDR++ (1/480).
pub(crate) const SSB_AGC_ATTACK: f32 = 0.002_083_333;
/// AGC decay coefficient for SSB modes — matches C++ SDR++ (1/4800).
pub(crate) const SSB_AGC_DECAY: f32 = 0.000_208_333;
/// AGC maximum gain for SSB modes.
pub(crate) const SSB_AGC_MAX_GAIN: f32 = 1e6;
/// AGC maximum output amplitude for SSB modes.
pub(crate) const SSB_AGC_MAX_OUTPUT: f32 = 10.0;
/// AGC initial gain for SSB modes.
pub(crate) const SSB_AGC_INIT_GAIN: f32 = 1.0;

/// Process mono audio through AGC and convert to stereo.
///
/// Shared helper for SSB modes (USB, LSB, DSB) to avoid code duplication.
pub(crate) fn process_with_agc_to_stereo(
    agc: &mut sdr_dsp::loops::Agc,
    mono_in: &[f32],
    agc_buf: &mut Vec<f32>,
    stereo_out: &mut [Stereo],
) -> Result<usize, DspError> {
    let count = mono_in.len();
    agc_buf.resize(count, 0.0);
    agc.process_f32(&mono_in[..count], &mut agc_buf[..count])?;
    sdr_dsp::convert::mono_to_stereo(&agc_buf[..count], &mut stereo_out[..count])?;
    Ok(count)
}

pub use am::AmDemodulator;
pub use cw::CwDemodulator;
pub use dsb::DsbDemodulator;
pub use lrpt::LrptDemodulator;
pub use lsb::LsbDemodulator;
pub use nfm::NfmDemodulator;
pub use raw::RawDemodulator;
pub use usb::UsbDemodulator;
pub use wefax::WefaxDemodulator;
pub use wfm::WfmDemodulator;

use sdr_types::{Complex, DspError, Stereo};

/// VFO reference point — where the VFO marker sits relative to the passband.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VfoReference {
    /// VFO is at the center of the passband.
    Center,
    /// VFO is at the lower edge (USB convention).
    Lower,
    /// VFO is at the upper edge (LSB convention).
    Upper,
}

/// Static configuration describing a demodulator's capabilities and defaults.
#[derive(Clone, Debug)]
#[allow(clippy::struct_excessive_bools)]
pub struct DemodConfig {
    /// IF (intermediate frequency) sample rate in Hz that this demod expects.
    pub if_sample_rate: f64,
    /// Audio sample rate produced by this demod (before AF chain resampling).
    pub af_sample_rate: f64,
    /// Default channel bandwidth in Hz.
    pub default_bandwidth: f64,
    /// Minimum allowed bandwidth in Hz.
    pub min_bandwidth: f64,
    /// Maximum allowed bandwidth in Hz.
    pub max_bandwidth: f64,
    /// Whether the bandwidth is locked (cannot be changed by the user).
    pub bandwidth_locked: bool,
    /// Default frequency snap interval in Hz (0 = no snap).
    pub default_snap_interval: f64,
    /// Where the VFO marker sits relative to the passband.
    pub vfo_reference: VfoReference,
    /// Whether deemphasis filtering is applicable to this mode.
    pub deemp_allowed: bool,
    /// Whether the software IF AGC may run. Modes that hand the IQ (or
    /// a symbol stream) through with its amplitude intact — Raw, LRPT,
    /// CW — must not have it flattened by a 1e6-gain AGC (#738).
    pub if_agc_allowed: bool,
    /// Whether FM IF noise reduction is applicable.
    pub fm_if_nr_allowed: bool,
    /// Whether noise blanker is applicable.
    pub nb_allowed: bool,
    /// Whether high-pass filter is applicable.
    pub high_pass_allowed: bool,
    /// Whether squelch is applicable.
    pub squelch_allowed: bool,
    /// Whether signals of this mode have a steady envelope or a carrier as
    /// a rule, so that auto-squelch can tell static by the lack of one: FM
    /// and AM. Speech in SSB, and CW, have neither. Nor do some signals of
    /// the modes that are said to, such as pulsed digital ones in NFM: see
    /// [`sdr_dsp::noise::PowerSquelch::set_carrier_expected`].
    pub carrier_expected: bool,
}

/// Trait for all demodulator implementations.
///
/// Each demod converts complex IF samples into stereo audio. The IF sample
/// rate is fixed per mode (see [`DemodConfig::if_sample_rate`]).
pub trait Demodulator {
    /// Process complex IF samples into stereo audio.
    ///
    /// # Errors
    ///
    /// Returns `DspError` on buffer size or processing errors.
    fn process(&mut self, input: &[Complex], output: &mut [Stereo]) -> Result<usize, DspError>;

    /// Update the channel bandwidth.
    fn set_bandwidth(&mut self, bw: f64);

    /// Get the static configuration for this demod mode.
    fn config(&self) -> &DemodConfig;

    /// Human-readable name of this demod mode.
    fn name(&self) -> &'static str;

    /// Enable or disable stereo decode (WFM only, no-op for other modes).
    fn set_stereo(&mut self, _enabled: bool) {}
}

/// Create a boxed demodulator for the given mode.
///
/// # Errors
///
/// Returns `DspError::InvalidParameter` if the demod cannot be constructed.
pub fn create_demodulator(
    mode: sdr_types::DemodMode,
) -> Result<Box<dyn Demodulator + Send>, DspError> {
    use sdr_types::DemodMode;
    match mode {
        DemodMode::Wfm => Ok(Box::new(WfmDemodulator::new()?)),
        DemodMode::Nfm => Ok(Box::new(NfmDemodulator::new()?)),
        DemodMode::Am => Ok(Box::new(AmDemodulator::new()?)),
        DemodMode::Usb => Ok(Box::new(UsbDemodulator::new()?)),
        DemodMode::Lsb => Ok(Box::new(LsbDemodulator::new()?)),
        DemodMode::Dsb => Ok(Box::new(DsbDemodulator::new()?)),
        DemodMode::Cw => Ok(Box::new(CwDemodulator::new()?)),
        DemodMode::Raw => Ok(Box::new(RawDemodulator::new())),
        DemodMode::Lrpt => Ok(Box::new(LrptDemodulator::new())),
        DemodMode::Wefax => Ok(Box::new(WefaxDemodulator::new()?)),
    }
}

/// Default passband bandwidth (Hz) for a given demod mode.
///
/// Instantiates a demodulator and reads its `config().default_bandwidth`
/// — keeps a single source of truth (the per-demod module constants)
/// without re-declaring them here. Cost is one `Box::new` per call;
/// callers should cache if they need it in a hot path, but UI
/// comparisons on every demod-mode change are cheap enough.
///
/// # Errors
///
/// Returns `DspError` if demod construction fails. This isn't
/// expected for any variant in [`sdr_types::DemodMode`] — every
/// mode has a valid constructor today — but propagating the error
/// is better than coercing to `0.0`, which would leave callers
/// dispatching `SetBandwidth(0.0)` and silently break the radio.
pub fn default_bandwidth_for_mode(mode: sdr_types::DemodMode) -> Result<f64, DspError> {
    Ok(create_demodulator(mode)?.config().default_bandwidth)
}

/// Maximum bandwidth (Hz) the demodulator will accept for the
/// given mode. UI uses this to clamp the Radio panel's
/// bandwidth `SpinRow` to the active demod's actual range —
/// without it the `SpinRow` allows up to a global cap (250 kHz)
/// while NFM / AM / SSB / CW silently reject anything past
/// their own per-mode max, producing the audio-stutter symptom
/// in issue #505 (channel filter widens, demod's audio LPF
/// stays at the previous value, demod processes IQ wildly out
/// of its design assumptions).
///
/// Same caveats as [`default_bandwidth_for_mode`] — constructs
/// a throwaway demodulator each call to read its config; cheap
/// enough for UI use on demod-mode changes.
///
/// # Errors
///
/// Returns `DspError` if demod construction fails. Same
/// "shouldn't happen for any current variant" guarantee as
/// `default_bandwidth_for_mode`. Per issue #505.
pub fn max_bandwidth_for_mode(mode: sdr_types::DemodMode) -> Result<f64, DspError> {
    Ok(create_demodulator(mode)?.config().max_bandwidth)
}

/// Minimum bandwidth (Hz) the demodulator will accept for the
/// given mode. Companion to [`max_bandwidth_for_mode`] for
/// the same reason — see #505. Especially important for CW
/// (50 Hz min vs the panel's previous 100 Hz floor).
///
/// # Errors
///
/// See [`max_bandwidth_for_mode`].
pub fn min_bandwidth_for_mode(mode: sdr_types::DemodMode) -> Result<f64, DspError> {
    Ok(create_demodulator(mode)?.config().min_bandwidth)
}

/// Whether the given mode allows squelch, manual or auto. Companion to
/// [`max_bandwidth_for_mode`], with the same caveats.
///
/// # Errors
///
/// See [`max_bandwidth_for_mode`].
pub fn squelch_allowed_for_mode(mode: sdr_types::DemodMode) -> Result<bool, DspError> {
    Ok(create_demodulator(mode)?.config().squelch_allowed)
}

/// Whether the given mode allows the noise blanker. Companion to
/// [`max_bandwidth_for_mode`], with the same caveats.
///
/// # Errors
///
/// See [`max_bandwidth_for_mode`].
pub fn nb_allowed_for_mode(mode: sdr_types::DemodMode) -> Result<bool, DspError> {
    Ok(create_demodulator(mode)?.config().nb_allowed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use sdr_types::DemodMode;

    #[test]
    fn test_create_all_demods() {
        let modes = [
            DemodMode::Wfm,
            DemodMode::Nfm,
            DemodMode::Am,
            DemodMode::Usb,
            DemodMode::Lsb,
            DemodMode::Dsb,
            DemodMode::Cw,
            DemodMode::Raw,
            DemodMode::Lrpt,
            DemodMode::Wefax,
        ];
        for mode in modes {
            let demod = create_demodulator(mode);
            assert!(demod.is_ok(), "failed to create demod for {mode:?}");
        }
    }

    #[test]
    fn test_demod_configs_have_valid_ranges() {
        let modes = [
            DemodMode::Wfm,
            DemodMode::Nfm,
            DemodMode::Am,
            DemodMode::Usb,
            DemodMode::Lsb,
            DemodMode::Dsb,
            DemodMode::Cw,
            DemodMode::Raw,
            DemodMode::Lrpt,
            DemodMode::Wefax,
        ];
        for mode in modes {
            let demod = create_demodulator(mode).unwrap();
            let cfg = demod.config();
            assert!(cfg.if_sample_rate > 0.0, "{mode:?} IF SR must be > 0");
            assert!(cfg.af_sample_rate > 0.0, "{mode:?} AF SR must be > 0");
            assert!(
                cfg.min_bandwidth <= cfg.default_bandwidth,
                "{mode:?} min_bw <= default_bw"
            );
            assert!(
                cfg.default_bandwidth <= cfg.max_bandwidth,
                "{mode:?} default_bw <= max_bw"
            );
            assert!(!demod.name().is_empty(), "{mode:?} name must not be empty");
        }
    }

    #[test]
    fn min_max_bandwidth_for_mode_match_demod_config() {
        // Pin the helpers' contract: they MUST return the same
        // min/max as `DemodConfig` for every mode. The UI uses
        // them to clamp the Radio panel SpinRow's allowed range
        // (issue #505); a divergence here would let the row
        // accept values the demod silently rejects.
        let modes = [
            DemodMode::Wfm,
            DemodMode::Nfm,
            DemodMode::Am,
            DemodMode::Usb,
            DemodMode::Lsb,
            DemodMode::Dsb,
            DemodMode::Cw,
            DemodMode::Raw,
            DemodMode::Lrpt,
            DemodMode::Wefax,
        ];
        for mode in modes {
            let demod = create_demodulator(mode).unwrap();
            let cfg = demod.config();
            let min = min_bandwidth_for_mode(mode).unwrap();
            let max = max_bandwidth_for_mode(mode).unwrap();
            assert!(
                (min - cfg.min_bandwidth).abs() < f64::EPSILON,
                "{mode:?}: min_bandwidth_for_mode {min} != DemodConfig {}",
                cfg.min_bandwidth,
            );
            assert!(
                (max - cfg.max_bandwidth).abs() < f64::EPSILON,
                "{mode:?}: max_bandwidth_for_mode {max} != DemodConfig {}",
                cfg.max_bandwidth,
            );
        }
    }

    #[test]
    fn nb_allowed_for_mode_pins_known_values() {
        for (mode, allowed) in [
            (DemodMode::Am, true),
            (DemodMode::Dsb, true),
            (DemodMode::Nfm, false),
            (DemodMode::Cw, false),
        ] {
            assert_eq!(nb_allowed_for_mode(mode).unwrap(), allowed, "{mode:?}");
        }
    }

    #[test]
    fn min_bandwidth_for_mode_pins_known_values() {
        // Per-mode bandwidth boundaries the panel range calc
        // relies on. Named constants rather than inline literals
        // so a future boundary shift is auditable in diffs. Per
        // `CodeRabbit` round 1 on PR #548.
        const EXPECTED_NFM_MAX_BW_HZ: f64 = 50_000.0;
        const EXPECTED_WFM_MAX_BW_HZ: f64 = 250_000.0;
        const EXPECTED_CW_MAX_BW_HZ: f64 = 500.0;
        const EXPECTED_CW_MIN_BW_HZ: f64 = 50.0;

        assert!(
            (max_bandwidth_for_mode(DemodMode::Nfm).unwrap() - EXPECTED_NFM_MAX_BW_HZ).abs()
                < f64::EPSILON
        );
        assert!(
            (max_bandwidth_for_mode(DemodMode::Wfm).unwrap() - EXPECTED_WFM_MAX_BW_HZ).abs()
                < f64::EPSILON
        );
        assert!(
            (max_bandwidth_for_mode(DemodMode::Cw).unwrap() - EXPECTED_CW_MAX_BW_HZ).abs()
                < f64::EPSILON
        );
        assert!(
            (min_bandwidth_for_mode(DemodMode::Cw).unwrap() - EXPECTED_CW_MIN_BW_HZ).abs()
                < f64::EPSILON
        );
    }
}
