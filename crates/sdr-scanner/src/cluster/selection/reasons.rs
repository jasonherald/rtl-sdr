//! Why the selector moves, for the log. It decides nothing by it.

use super::{Carrier, ClusterSelector, GateReport};
use crate::ChangeReason;
use crate::cluster::change::{Change, PathState};

impl ClusterSelector {
    /// The change of the last interval. If there were two, the second one:
    /// a reply that a priority check interrupts at once is not heard.
    pub(in crate::cluster) fn take_change(&mut self) -> Option<Change> {
        self.change.take()
    }

    pub(super) fn note(&mut self, slot: usize, to: PathState, reason: ChangeReason) {
        self.change = Some(Change {
            index: self.members[slot].index,
            to,
            reason,
        });
    }
}

impl GateReport {
    /// Why a check ends without a call. `carrier` says whether the spectrum
    /// still has one.
    pub(super) fn unconfirmed(gates: Option<&Self>, carrier: bool) -> ChangeReason {
        match gates {
            _ if !carrier => ChangeReason::CarrierEnded,
            Some(gate) if gate.carrier == Carrier::Calibrating => ChangeReason::NotSettled,
            Some(gate) if gate.carrier == Carrier::Closed => ChangeReason::SquelchClosed,
            Some(gate) if gate.tone_pending => ChangeReason::ToneNotConfirmed,
            Some(gate) if !gate.audio_open => ChangeReason::VoiceNotConfirmed,
            _ => ChangeReason::NotConfirmed,
        }
    }

    /// Why a call is no longer heard.
    pub(super) fn lost(gates: Option<&Self>) -> ChangeReason {
        match gates {
            Some(gate) if gate.carrier == Carrier::Calibrating => ChangeReason::SquelchRestarted,
            Some(gate) if gate.carrier != Carrier::Open => ChangeReason::CarrierEnded,
            Some(gate) if gate.tone_pending => ChangeReason::ToneLost,
            Some(gate) if !gate.audio_open => ChangeReason::VoiceLost,
            _ => ChangeReason::CarrierEnded,
        }
    }
}
