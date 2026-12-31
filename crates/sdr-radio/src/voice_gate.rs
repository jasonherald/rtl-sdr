//! The voice squelch: the caller's own setting, and the setting of the
//! scanned channel that overrides it for as long as the scanner is there.
use std::mem::discriminant;

use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_types::DemodMode;

use crate::{RadioError, RadioModule};

pub(crate) struct VoiceGate {
    /// Kept while an override is in force, so that it comes back after it.
    preference: VoiceSquelchMode,
    channel: Option<VoiceSquelchMode>,
}

impl VoiceGate {
    pub(crate) fn new() -> Self {
        Self {
            preference: VoiceSquelchMode::Off,
            channel: None,
        }
    }

    fn in_force(&self) -> VoiceSquelchMode {
        self.channel.unwrap_or(self.preference)
    }

    /// What the AF chain runs in `mode`: the detectors are made for NFM
    /// speech and would mangle other audio (#737).
    pub(crate) fn live_in(&self, mode: DemodMode) -> VoiceSquelchMode {
        live(mode, self.in_force())
    }
}

fn live(mode: DemodMode, voice: VoiceSquelchMode) -> VoiceSquelchMode {
    if mode == DemodMode::Nfm {
        voice
    } else {
        VoiceSquelchMode::Off
    }
}

fn threshold(mode: VoiceSquelchMode) -> Option<f32> {
    match mode {
        VoiceSquelchMode::Off => None,
        VoiceSquelchMode::Syllabic { threshold } => Some(threshold),
        VoiceSquelchMode::Snr { threshold_db } => Some(threshold_db),
    }
}

/// `Off` carries no threshold, so it stays as it is.
fn with_threshold(mode: VoiceSquelchMode, threshold: f32) -> VoiceSquelchMode {
    match mode {
        VoiceSquelchMode::Off => VoiceSquelchMode::Off,
        VoiceSquelchMode::Syllabic { .. } => VoiceSquelchMode::Syllabic { threshold },
        VoiceSquelchMode::Snr { .. } => VoiceSquelchMode::Snr {
            threshold_db: threshold,
        },
    }
}

impl RadioModule {
    /// Set the voice-activity squelch mode. `Off` is the default
    /// (audio passes through unchanged). `Syllabic(threshold)` runs
    /// a ~4 Hz envelope-modulation detector for speech-cadence
    /// detection. `Snr(threshold_db)` runs a voice-band vs out-of-
    /// voice-band power ratio detector. Persists across mode
    /// changes, and is live in NFM only.
    ///
    /// This is the caller's own setting. It takes effect at once, so it
    /// ends an override by the current channel.
    ///
    /// See [`sdr_dsp::voice_squelch`] for the underlying DSP.
    ///
    /// # Errors
    ///
    /// Returns [`RadioError::Dsp`] if the mode carries a non-
    /// finite or otherwise invalid threshold.
    pub fn set_voice_squelch_mode(&mut self, mode: VoiceSquelchMode) -> Result<(), RadioError> {
        self.arm_voice_squelch(mode)?;
        self.voice_gate.preference = mode;
        self.voice_gate.channel = None;
        Ok(())
    }

    /// Put the setting of the channel that the scanner has reached in force,
    /// or the caller's own again if the channel has none.
    ///
    /// # Errors
    ///
    /// Returns [`RadioError::Dsp`] for an invalid threshold. The caller's
    /// own setting is in force then.
    pub fn set_voice_squelch_override(
        &mut self,
        channel: Option<VoiceSquelchMode>,
    ) -> Result<(), RadioError> {
        let Some(mode) = channel else {
            self.clear_voice_squelch_override();
            return Ok(());
        };
        if let Err(error) = self.arm_voice_squelch(mode) {
            self.clear_voice_squelch_override();
            return Err(error);
        }
        self.voice_gate.channel = channel;
        Ok(())
    }

    /// Put the caller's own setting back in force, as at the end of a scan.
    /// Without an override the detector runs on untouched.
    pub fn clear_voice_squelch_override(&mut self) {
        if self.voice_gate.channel.take().is_none() {
            return;
        }
        // It was valid when it was set.
        if let Err(error) = self.arm_voice_squelch(self.voice_gate.preference) {
            tracing::warn!(%error, "voice squelch not restored after a channel's own");
        }
    }

    /// Validate first: `Off` is live outside NFM, so an invalid threshold
    /// would otherwise skip the check in the AF chain, be kept, and fail on
    /// the return to NFM (CR round 1 on PR #790).
    ///
    /// A detector of the same kind keeps running and takes the threshold. A
    /// new one starts closed, which would cut off the call being heard.
    fn arm_voice_squelch(&mut self, mode: VoiceSquelchMode) -> Result<(), RadioError> {
        mode.validate()?;
        let wanted = live(self.current_mode(), mode);
        if discriminant(&wanted) != discriminant(&self.af_chain.voice_squelch_mode()) {
            self.af_chain.set_voice_squelch_mode(wanted)?;
        } else if let Some(threshold) = threshold(wanted) {
            self.af_chain.set_voice_squelch_threshold(threshold)?;
        }
        Ok(())
    }

    /// The voice squelch in force: the scanned channel's own if it has one,
    /// else [`Self::voice_squelch_preference`]. It gates in NFM only.
    pub fn voice_squelch_mode(&self) -> VoiceSquelchMode {
        self.voice_gate.in_force()
    }

    /// The voice squelch as the caller set it, also while a scanned channel
    /// overrides it. A plan for other channels goes by this one.
    pub fn voice_squelch_preference(&self) -> VoiceSquelchMode {
        self.voice_gate.preference
    }

    /// The voice squelch of the scanned channel while it overrides the
    /// caller's own. `None` without one, after an edit by the caller, and
    /// for a channel whose setting was refused.
    pub fn voice_squelch_override(&self) -> Option<VoiceSquelchMode> {
        self.voice_gate.channel
    }

    /// Returns the voice-squelch gate state: `true` when the
    /// detector has opened (speech-like content present) or when
    /// the mode is `Off` (gate permanently open). `false` when
    /// an active detector has the gate closed.
    pub fn voice_squelch_open(&self) -> bool {
        self.af_chain.voice_squelch_open()
    }

    /// Update the voice-squelch threshold of the mode in force: for
    /// `Syllabic` a normalized envelope-ratio value (positive, unitless),
    /// for `Snr` dB. The result is the caller's own setting from here on, as
    /// with [`Self::set_voice_squelch_mode`]. No-op when that is `Off`.
    ///
    /// # Errors
    ///
    /// Returns [`RadioError::Dsp`] if the threshold is non-finite
    /// or (for syllabic) non-positive.
    pub fn set_voice_squelch_threshold(&mut self, threshold: f32) -> Result<(), RadioError> {
        let in_force = self.voice_gate.in_force();
        // A channel that switches the squelch off has no threshold, so the
        // edit was made for the caller's own mode, before the hop.
        let base = if in_force.is_active() {
            in_force
        } else {
            self.voice_gate.preference
        };
        let mode = with_threshold(base, threshold);
        if !mode.is_active() {
            // Nothing to change, but a non-finite value is still refused.
            self.af_chain.set_voice_squelch_threshold(threshold)?;
        }
        self.arm_voice_squelch(mode)?;
        self.voice_gate.preference = mode;
        self.voice_gate.channel = None;
        Ok(())
    }
}
