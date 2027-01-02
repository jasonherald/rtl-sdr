//! Why the scanner changed its state, as data for a log line. Nothing in the
//! scanner or the controller decides by it.

/// What made the scanner go from one state to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeReason {
    // The scan starts.
    Enabled,
    /// A lockout was lifted while there was no channel to scan.
    Unlocked,
    /// A new list came while there was no channel to scan.
    ChannelsAdded,
    // The scanner leaves a channel.
    /// There was no carrier when the dwell ran out. There can have been one
    /// before, which waited for its tone or voice.
    DwellOver,
    /// Auto-squelch had no threshold by the end of the time for checks.
    NotSettled,
    /// There was a carrier, but the tone did not come in time.
    ToneNotConfirmed,
    /// There was a carrier, but no voice in time.
    VoiceNotConfirmed,
    HangOver,
    LockedOut,
    /// The channel is no longer in the list, or is tuned in another way.
    ChannelsChanged,
    Disabled,
    // The scanner stays on the channel.
    /// The time for the receiver to settle after a hop is over.
    Arrived,
    /// The squelch opened during the dwell.
    Opened,
    /// The squelch was open already when the receiver had settled.
    OpenOnArrival,
    /// The squelch opened again during the hang.
    Reply,
    /// What was open on arrival closed at once. It can have been the end of
    /// the samples from the channel before.
    ClosedOnArrival,
    /// Auto-squelch was started anew during a call.
    SquelchRestarted,
    /// The carrier is gone. In a cluster scan, this can be before the channel
    /// was confirmed.
    CarrierEnded,
    /// The tone is gone, and the carrier is still there.
    ToneLost,
    /// The voice is gone, and the carrier is still there.
    VoiceLost,
    // Only in a cluster scan, where the spectrum names the channels to check.
    /// There was a carrier in the spectrum, and the squelch did not open.
    SquelchClosed,
    /// The time for a check ran out, and the gates gave no other reason.
    NotConfirmed,
    /// A channel with priority interrupts the one that is heard, or takes
    /// the place of one that waited to return.
    PriorityCheck,
    /// The channel that was interrupted is confirmed again.
    Returned,
}

impl ChangeReason {
    /// The `reason` of a log line.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Unlocked => "unlocked",
            Self::ChannelsAdded => "channels_added",
            Self::DwellOver => "dwell_over",
            Self::NotSettled => "not_settled",
            Self::ToneNotConfirmed => "tone_not_confirmed",
            Self::VoiceNotConfirmed => "voice_not_confirmed",
            Self::HangOver => "hang_over",
            Self::LockedOut => "locked_out",
            Self::ChannelsChanged => "channels_changed",
            Self::Disabled => "disabled",
            Self::Arrived => "arrived",
            Self::Opened => "opened",
            Self::OpenOnArrival => "open_on_arrival",
            Self::Reply => "reply",
            Self::ClosedOnArrival => "closed_on_arrival",
            Self::SquelchRestarted => "squelch_restarted",
            Self::CarrierEnded => "carrier_ended",
            Self::ToneLost => "tone_lost",
            Self::VoiceLost => "voice_lost",
            Self::SquelchClosed => "squelch_closed",
            Self::NotConfirmed => "not_confirmed",
            Self::PriorityCheck => "priority_check",
            Self::Returned => "returned",
        }
    }

    /// Whether a scan starts with this change, if there is a channel for it.
    #[must_use]
    pub fn starts_scan(self) -> bool {
        matches!(self, Self::Enabled | Self::Unlocked | Self::ChannelsAdded)
    }
}

/// How the scanner came to the channel that it tunes, or a cluster scan to
/// its window.
///
/// A rotation is one pass through the list from its start, without what is
/// locked out. A channel with priority is left out too, unless the list has
/// no others. The checks of such channels interrupt a rotation and do not
/// move its place in the list. A cluster scan leaves no window out of its
/// rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// The first channel of a rotation.
    NewRotation,
    SameRotation,
    PriorityCheck,
}
