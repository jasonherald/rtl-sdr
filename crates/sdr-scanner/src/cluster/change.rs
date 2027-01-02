//! What happens to the channels of a window, and why, as data for a log
//! line. Nothing in the receiver or the controller decides by it.

use crate::ChangeReason;
use arrayvec::ArrayVec;
use sdr_dsp::noise::PowerSquelchDiagnostic;

/// What the receive path of a window does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathState {
    /// It waits for a carrier. The channel was given up.
    Searching,
    /// It checks a channel with priority, and the call in progress is muted.
    /// Any other check is told by its outcome alone.
    Checking,
    Listening,
    Hanging,
    /// Only in a Range Search: the hang is over, and the user holds the
    /// receiver on the channel.
    Held,
}

impl PathState {
    /// The `state` of a log line.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Searching => "searching",
            Self::Checking => "checking",
            Self::Listening => "listening",
            Self::Hanging => "hanging",
            Self::Held => "held",
        }
    }
}

/// A change of the path, with the channel that it is about.
#[derive(Debug, Clone, Copy)]
pub struct PathChange {
    pub freq_hz: u64,
    pub to: PathState,
    pub reason: ChangeReason,
    /// The channel had a call already. Otherwise `Listening` is a new stop,
    /// and `Searching` a check that did not become one.
    pub was_heard: bool,
    /// The power squelch of that channel after the interval that made the
    /// change. `None` if the path had no samples of the channel then.
    pub gate: Option<PowerSquelchDiagnostic>,
    /// Whether the auto-squelch in `gate` started with the quiet level from
    /// before the call. Otherwise it settled, or there is none.
    pub remembered: bool,
}

/// The most changes of one interval: the calls that waited, of which there
/// can be two, and the channel of the path itself.
const MAX_CHANGES: usize = 3;

/// The changes that are not told yet, in order.
pub(super) type Changes<T> = ArrayVec<T, MAX_CHANGES>;

/// The same as the selector knows it, by the index of the channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Change {
    pub(super) index: usize,
    pub(super) to: PathState,
    pub(super) reason: ChangeReason,
    pub(super) was_heard: bool,
}
