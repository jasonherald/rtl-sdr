//! What the selected path is used for, and since when.

use super::gates::{Carrier, GateReport};
use super::{ChannelActivity, Member};

/// While another path is being verified only the detector can see the
/// old channel. Give brief RF dropouts the same grace as its live gate.
#[derive(Clone, Copy)]
pub(super) struct Held {
    pub(super) slot: usize,
    pub(super) missing_since: Option<u64>,
}

impl Held {
    pub(super) fn track(
        mut self,
        clock: u64,
        activity: &[ChannelActivity],
        members: &[Member],
    ) -> Option<Self> {
        let hang = members[self.slot].hang;
        if self
            .missing_since
            .is_some_and(|since| clock - since >= hang)
        {
            return None;
        }
        if activity[self.slot].candidate {
            self.missing_since = None;
        } else if hang == 0 {
            return None;
        } else {
            self.missing_since.get_or_insert(clock);
        }
        Some(self)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Probe {
    pub(super) slot: usize,
    pub(super) since: u64,
    pub(super) held: Option<Held>,
    pub(super) provisional: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Hang {
    pub(super) since: u64,
    pub(super) carrier_ended: bool,
    pub(super) reply_since: Option<u64>,
    pub(super) pending_at_deadline: bool,
}

impl Hang {
    pub(super) fn expired(
        &mut self,
        clock: u64,
        member: &Member,
        gates: Option<&GateReport>,
    ) -> bool {
        self.carrier_ended |= gates.is_some_and(|g| g.carrier == Carrier::Closed);
        let pending = gates.is_some_and(|g| g.pending_reply(member, self.carrier_ended));
        // As in Sequential, the configured hang is always available for
        // a confirmed reply. The probe limit only bounds an extension,
        // but its clock starts at first detection, never at hang expiry.
        if clock - self.since < member.hang {
            self.pending_at_deadline = pending;
            if pending {
                self.reply_since.get_or_insert(clock);
            }
            return false;
        }
        // Only a reply observed before expiry may finish verification.
        // Neither further pending reports nor a flicker extend this deadline.
        let verifying = self.pending_at_deadline
            && self
                .reply_since
                .is_some_and(|start| clock - start < member.reply_budget)
            && (pending || gates.is_some_and(|g| g.confirms(member)));
        !verifying
    }
}

#[derive(Clone, Copy)]
pub(super) enum Phase {
    Idle,
    Probe(Probe),
    Listening(usize),
    // Held Range Search VFO after the call and reply delay have ended.
    Pinned(usize),
    Hanging { slot: usize, timer: Hang },
}

impl Phase {
    pub(super) fn selected(self) -> Option<usize> {
        match self {
            Self::Idle => None,
            Self::Probe(Probe { slot, .. })
            | Self::Listening(slot)
            | Self::Pinned(slot)
            | Self::Hanging { slot, .. } => Some(slot),
        }
    }
}
