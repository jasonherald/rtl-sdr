//! Why the selector moves, for the log. It decides nothing by it.

use super::{Call, Carrier, ChannelActivity, ClusterSelector, GateReport, Held};
use crate::ChangeReason;
use crate::cluster::change::{Change, Changes, PathState};

impl ClusterSelector {
    /// What the last interval changed, in order.
    pub(in crate::cluster) fn take_changes(&mut self) -> Changes<Change> {
        std::mem::take(&mut self.changes)
    }

    pub(super) fn note(&mut self, slot: usize, to: PathState, reason: ChangeReason) {
        let member = &mut self.members[slot];
        let was_heard = member.call == Call::Heard;
        match to {
            PathState::Listening => member.call = Call::Heard,
            PathState::Searching | PathState::Held => member.call = Call::None,
            PathState::Checking | PathState::Hanging => {}
        }
        let change = Change {
            index: member.index,
            to,
            reason,
            was_heard,
        };
        // For the log alone, so one too many is not an error.
        let _ = self.changes.try_push(change);
    }

    /// A call that waits while the path is on another channel is over. If
    /// the check of its return has failed, that was its end already.
    pub(super) fn end_call(&mut self, slot: usize, reason: ChangeReason) {
        if self.members[slot].call == Call::Heard {
            self.note(slot, PathState::Searching, reason);
        }
    }

    /// Follow a call that waits, and note its end.
    pub(super) fn track_waiting(
        &mut self,
        old: Held,
        activity: &[ChannelActivity],
    ) -> Option<Held> {
        let held = old.track(self.clock, activity, &self.members);
        // Without a carrier the check of its return fails now as well. That
        // is the better end, because it has the levels of the channel.
        let check_fails = self.phase.selected() == Some(old.slot) && !activity[old.slot].candidate;
        if held.is_none() && !check_fails {
            self.end_call(old.slot, ChangeReason::HangOver);
        }
        held
    }

    /// The path is free, and the call that waits has no carrier now. The
    /// scan does not wait for it. Its end comes first, so that the last
    /// change is that of the path.
    pub(super) fn stop_waiting(&mut self) {
        let Some(old) = self
            .displaced
            .filter(|old| self.members[old.slot].call == Call::Heard)
        else {
            return;
        };
        let moved = std::mem::take(&mut self.changes);
        self.end_call(old.slot, ChangeReason::CarrierEnded);
        // For the log alone, as above.
        let _ = self.changes.try_extend_from_slice(&moved);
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
