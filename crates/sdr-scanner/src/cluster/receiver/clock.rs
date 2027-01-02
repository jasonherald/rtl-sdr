//! How many frames of audio an interval of IQ stands for.

use super::AUDIO_RATE;

// Advance once per released interval, including rejected pre-roll.
// Deferred intervals always span one full detector stride.
pub(super) struct AudioClock {
    pub(super) phase: f64,
    pub(super) rate: f64,
    pub(super) frames: usize,
}

impl AudioClock {
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub(super) fn advance(&mut self, pairs: usize, audible_frames: Option<usize>) -> usize {
        self.phase += pairs as f64 * AUDIO_RATE;
        // An IF decimator can defer a sample across a block boundary.
        // Count actual PCM during a call and reconcile any remainder in
        // silence, even if a handoff discards that decimator's history.
        let frames = audible_frames.unwrap_or_else(|| {
            let due = (self.phase / self.rate).floor() as usize;
            due.min(self.frames)
        });
        self.phase -= frames as f64 * self.rate;
        frames
    }
}
