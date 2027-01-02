//! Additional evidence for the first probe of a newly active channel.
//! A rejected check leaves normal verification in charge of the call.

use super::{
    ChangeReason, ClusterSelector, CtcssMode, GateReport, PathState, Phase, Selection,
    VoiceSquelchMode,
};

impl ClusterSelector {
    /// The receiver can prove a new arrival from quiet spectrum followed
    /// by continuous RF and fresh IF reports. Only the initial, unowned
    /// probe of a plain NFM channel can use that evidence.
    pub(in crate::cluster) fn verify_onset(
        &mut self,
        slot: usize,
        gate: GateReport,
        complete: bool,
    ) -> Option<Selection> {
        let Phase::Probe(probe) = self.phase else {
            return None;
        };
        let member = &self.members[slot];
        if probe.slot != slot
            || probe.held.is_some()
            || self.displaced.is_some()
            || gate.index != member.index
            || member.ctcss != CtcssMode::Off
            || member.voice != VoiceSquelchMode::Off
            || !gate.confirms(member)
        {
            return None;
        }
        if complete {
            if self.clock - probe.since < self.settle {
                return None;
            }
            self.phase = Phase::Listening(slot);
            self.note(slot, PathState::Listening, ChangeReason::Opened);
            self.begin_dwell();
        }
        Some(self.selection())
    }
}
