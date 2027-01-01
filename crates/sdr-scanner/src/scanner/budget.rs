//! How long the scanner waits for the gates to decide on a channel.

use super::{PROVISIONAL_CONFIRM_MS, ms_to_us};
use crate::SETTLE_MS;
use crate::events::SquelchState;
use sdr_dsp::tone_detect::{CTCSS_MIN_HITS, CTCSS_WINDOW_MS};
use sdr_dsp::voice_squelch::VOICE_SQUELCH_RMS_WINDOW_MS;

/// Both bookmark scanners allow for a partial first window, three full
/// windows and receiver warm-up. Sequential also uses this limit to
/// bound a stalled IF calibration, even when CTCSS is off.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "fixed count of whole 400 ms windows"
)]
pub(crate) const CTCSS_PROBE_MS: u32 =
    (CTCSS_MIN_HITS as u32 + 1) * CTCSS_WINDOW_MS as u32 + SETTLE_MS + PROVISIONAL_CONFIRM_MS;

/// Allow three voice decisions plus half a window for block alignment.
/// This covers a full 4 Hz syllable while keeping a busy, rejected
/// channel much shorter than the CTCSS check.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) const VOICE_PROBE_MS: u32 = (3.5 * VOICE_SQUELCH_RMS_WINDOW_MS) as u32;

pub(super) struct GateBudget {
    total_us: u64,
    voice_us: u64,
}

impl GateBudget {
    pub(super) fn new() -> Self {
        Self {
            total_us: ms_to_us(CTCSS_PROBE_MS),
            voice_us: ms_to_us(VOICE_PROBE_MS),
        }
    }

    /// Calibration overlaps receiver settling. Tone and voice integrate
    /// together, so waiting for a tone must not consume the voice-only
    /// allowance. All three checks share the same overall deadline.
    pub(super) fn advance(&mut self, gate: SquelchState, elapsed_us: u64) -> u64 {
        let dwell_elapsed = if gate == SquelchState::Calibrating {
            elapsed_us.saturating_sub(self.total_us)
        } else {
            elapsed_us
        };
        if gate.is_pending() {
            self.total_us = self.total_us.saturating_sub(elapsed_us);
        }
        if gate == SquelchState::PendingVoice {
            self.voice_us = self.voice_us.saturating_sub(elapsed_us);
        }
        dwell_elapsed
    }

    pub(super) fn verifying(&self, gate: SquelchState) -> bool {
        self.total_us > 0
            && (gate == SquelchState::PendingTone
                || (gate == SquelchState::PendingVoice && self.voice_us > 0))
    }
}
