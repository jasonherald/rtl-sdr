//! Events fed into the scanner by the DSP controller or UI.
//! No wall-clock time anywhere — sample-count is the only timing
//! primitive, matching the `AutoBreakMachine` pattern.

use std::num::NonZeroU32;

use crate::channel::{ChannelKey, ScannerChannel};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SquelchState {
    Open,
    /// Automatic IF squelch is still measuring the noise floor, or measures
    /// samples that the receiver had in its queue before the hop.
    Calibrating,
    /// IF squelch is open, but the requested CTCSS tone is unconfirmed.
    PendingTone,
    /// The carrier and any required tone passed, but voice squelch is closed.
    PendingVoice,
    Closed,
}

impl SquelchState {
    /// The scanner is waiting for a carrier or audio decision.
    pub(crate) fn is_pending(self) -> bool {
        matches!(
            self,
            Self::Calibrating | Self::PendingTone | Self::PendingVoice
        )
    }
}

#[derive(Debug, Clone)]
pub enum ScannerEvent {
    /// Fired by the DSP controller on every IQ block arrival.
    /// `samples_consumed` is block length; `sample_rate_hz`
    /// anchors the ms→sample conversion for dwell/hang/settle.
    ///
    /// Typed as `NonZeroU32` so the ms→sample math's zero-rate
    /// invariant is enforced at compile time rather than via a
    /// runtime debug-assert that silently degrades in release
    /// builds. Callers wrap the source sample rate with
    /// `NonZeroU32::new(rate).expect("source rate > 0")` — this
    /// is always true for any live SDR source.
    SampleTick {
        samples_consumed: u32,
        sample_rate_hz: NonZeroU32,
    },

    /// Scanner squelch transition. Only a confirmed opening unmutes audio.
    SquelchEdge(SquelchState),

    /// User added / removed / edited a scannable bookmark.
    /// Scanner swaps its channel list and recovers a sensible
    /// rotation position.
    ChannelsChanged(Vec<ScannerChannel>),

    /// Master scanner on/off toggle.
    SetEnabled(bool),

    /// App-session-scoped lockout — the channel is skipped in rotation
    /// until `UnlockChannel` (or the channel disappears from the list).
    /// Disabling and re-enabling the scanner preserves lockouts; only
    /// the rotation cursor / hop counter / sweep state reset on disable.
    /// Per #757.
    LockoutChannel(ChannelKey),
    UnlockChannel(ChannelKey),
}
