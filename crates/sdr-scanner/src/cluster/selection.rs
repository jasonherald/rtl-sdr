//! One receive path per tuned window. A detector nomination can request
//! the path, but only a verified channel can own audio or transcription.

use super::change::{Change, PathState};
use super::{ChannelActivity, ClusterDetector};
use crate::{
    ChangeReason, SETTLE_MS, ScannerChannel,
    scanner::{CTCSS_PROBE_MS, PROVISIONAL_CONFIRM_MS, VOICE_PROBE_MS},
};
use sdr_dsp::noise::NOISE_FLOOR_SETTLE_BLOCKS;
use sdr_dsp::tone_detect::ctcss_tone_index;
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::RadioModule;
use sdr_radio::af_chain::CtcssMode;
use sdr_types::{DemodMode, NFM_MAX_BANDWIDTH, NFM_MIN_BANDWIDTH};

mod onset;
mod reasons;

// Leave room for voice integration and a fresh threshold decision
// after the last pass-through calibration block.
const POST_CALIBRATION_MS: f64 = 250.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SelectionError {
    #[error("Channel snapshot or detector frame does not match window membership")]
    InvalidMembership,
    #[error("Unsupported NFM channel or gate configuration at bookmark {index}")]
    InvalidChannel { index: usize },
    #[error("Detector sample clock did not advance")]
    StaleFrame,
    #[error("Gate report is for a different selection")]
    WrongPath,
}

/// Result at a detector frame boundary. All indices address the original
/// channel snapshot, never a frequency or a position in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Selection {
    /// Route the next samples to this VFO. On change, clear demodulator
    /// and gate history, apply the new profile and mute until confirmed.
    pub selected: Option<usize>,
    /// Confirmed speaker/transcript owner, retained during hang and
    /// tentative priority checks. Never announce an unverified candidate.
    pub owner: Option<usize>,
    /// Only this confirmed channel can supply audio and transcript samples.
    /// A receiver can release its verified onset after confirmation.
    pub audible: Option<usize>,
    /// A measured closure started the reply delay. Muted output alone
    /// is not a closure, e.g. when a fresh gate report was unavailable.
    pub hanging: bool,
    /// One idle dwell completed. Rotate if another window exists. With
    /// a single window keep feeding the same stream without retuning.
    pub advance: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Carrier {
    Disabled,
    Calibrating,
    Closed,
    Open,
}

/// Gate levels sampled after processing fresh IQ on the selected path.
/// The private fields prevent substituting detector power for IF squelch.
#[derive(Clone, Copy)]
pub struct GateReport {
    index: usize,
    carrier: Carrier,
    ctcss: CtcssMode,
    voice: VoiceSquelchMode,
    audio_open: bool,
    tone_pending: bool,
}

impl GateReport {
    /// Use the live IF and AF chains. An absent voice override inherits
    /// the device gate, whereas an absent CTCSS tone explicitly means off.
    pub fn from_radio(index: usize, radio: &RadioModule) -> Self {
        let if_chain = radio.if_chain();
        let carrier = if !if_chain.squelch_active() {
            Carrier::Disabled
        } else if !if_chain.squelch_ready() {
            Carrier::Calibrating
        } else if if_chain.squelch_open() {
            Carrier::Open
        } else {
            Carrier::Closed
        };
        let af = radio.af_chain();
        let ctcss = af.ctcss_mode();
        let tone_pending = ctcss != CtcssMode::Off && !af.ctcss_sustained();
        Self {
            index,
            carrier,
            ctcss,
            voice: af.voice_squelch_mode(),
            tone_pending,
            audio_open: radio.current_mode() == DemodMode::Nfm
                && !tone_pending
                && af.voice_squelch_open(),
        }
    }

    #[cfg(test)]
    pub(crate) fn test_nfm(index: usize, open: bool) -> Self {
        Self {
            index,
            carrier: if open { Carrier::Open } else { Carrier::Closed },
            ctcss: CtcssMode::Off,
            voice: VoiceSquelchMode::Off,
            audio_open: true,
            tone_pending: false,
        }
    }

    fn confirms(&self, member: &Member) -> bool {
        self.matches_carrier(member) && self.audio_open
    }

    fn matches_carrier(&self, member: &Member) -> bool {
        self.carrier == Carrier::Open && self.ctcss == member.ctcss && member.voice == self.voice
    }

    fn pending_reply(&self, member: &Member, carrier_ended: bool) -> bool {
        if !self.matches_carrier(member) {
            return false;
        }
        // Losing voice while the transmitter stays keyed starts a normal
        // hang. Only a measured IF closure resets the voice detector.
        if self.voice.is_active() {
            carrier_ended && !self.audio_open
        } else {
            self.tone_pending
        }
    }
}

struct Member {
    index: usize,
    priority: bool,
    hang: u64,
    budget: u64,
    reply_budget: u64,
    ctcss: CtcssMode,
    voice: VoiceSquelchMode,
    // One attempt per idle rotation. A rejected carrier also has to
    // drop out of the detector before it can consume another probe.
    attempted: bool,
    rejected: bool,
}

impl Member {
    fn new(
        index: usize,
        channel: &ScannerChannel,
        rate: f64,
        warmup_budget: u64,
        device_voice: VoiceSquelchMode,
    ) -> Result<Self, SelectionError> {
        let ctcss = channel.ctcss.unwrap_or(CtcssMode::Off);
        let voice = channel.voice_squelch.unwrap_or(device_voice);
        if channel.demod_mode != DemodMode::Nfm
            || matches!(ctcss, CtcssMode::Tone(hz) if ctcss_tone_index(hz).is_none())
            || voice.validate().is_err()
            || !(NFM_MIN_BANDWIDTH..=NFM_MAX_BANDWIDTH).contains(&channel.bandwidth)
            || channel.bandwidth > rate
        {
            return Err(SelectionError::InvalidChannel { index });
        }
        // A tone needs consecutive full windows and may start in a partial one.
        let budget = match ctcss {
            CtcssMode::Off => warmup_budget,
            CtcssMode::Tone(_) => warmup_budget.max(samples(rate, f64::from(CTCSS_PROBE_MS))),
        };
        // A reply uses the settled path. Voice and CTCSS integrate in
        // parallel, so a combined check shares one tone deadline.
        let reply_budget = match ctcss {
            CtcssMode::Tone(_) => budget,
            CtcssMode::Off if voice.is_active() => samples(rate, f64::from(VOICE_PROBE_MS)),
            CtcssMode::Off => 0,
        };
        Ok(Self {
            index,
            priority: channel.priority > 0,
            hang: samples(rate, f64::from(channel.hang_ms)),
            budget,
            reply_budget,
            ctcss,
            voice,
            attempted: false,
            rejected: false,
        })
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn samples(rate: f64, ms: f64) -> u64 {
    (rate * ms / 1_000.0).ceil() as u64
}

/// While another path is being verified only the detector can see the
/// old channel. Give brief RF dropouts the same grace as its live gate.
#[derive(Clone, Copy)]
struct Held {
    slot: usize,
    missing_since: Option<u64>,
}

impl Held {
    fn track(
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
struct Probe {
    slot: usize,
    since: u64,
    held: Option<Held>,
    provisional: bool,
}

#[derive(Clone, Copy)]
struct Hang {
    since: u64,
    carrier_ended: bool,
    reply_since: Option<u64>,
    pending_at_deadline: bool,
}

impl Hang {
    fn expired(&mut self, clock: u64, member: &Member, gates: Option<&GateReport>) -> bool {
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
enum Phase {
    Idle,
    Probe(Probe),
    Listening(usize),
    // Held Range Search VFO after the call and reply delay have ended.
    Pinned(usize),
    Hanging { slot: usize, timer: Hang },
}

impl Phase {
    fn selected(self) -> Option<usize> {
        match self {
            Self::Idle => None,
            Self::Probe(Probe { slot, .. })
            | Self::Listening(slot)
            | Self::Pinned(slot)
            | Self::Hanging { slot, .. } => Some(slot),
        }
    }
}

/// Sample-clocked selection within one already tuned, settled window.
/// Allocate at setup. Each update uses only the precomputed member table.
/// A failed probe is suppressed until the detector sees that carrier
/// release. A tone change alone on a continuous carrier cannot retry it.
/// A single path must mute during verification and again while reacquiring
/// a displaced channel. At 10 ms intervals a failed tone probe followed
/// by a continuously open manual IF gate costs 1.86 s of audio. Each path
/// needs its own fresh tone and voice history, including on return.
pub struct ClusterSelector {
    members: Vec<Member>,
    phase: Phase,
    clock: u64,
    dwell_until: u64,
    dwell: u64,
    settle: u64,
    confirm: u64,
    interrupt: bool,
    enabled: bool,
    displaced: Option<Held>,
    // Only Range Search walks a directed list. Bookmark scans keep their
    // own priority and retry rules without a cursor.
    sweep_from: Option<usize>,
    pinned: bool,
    /// For the log. See [`Self::take_change`].
    change: Option<Change>,
}

impl ClusterSelector {
    /// Use the detector's snapshot, window and effective IQ rate. Capture
    /// the device voice setting before applying any bookmark overrides.
    /// Rebuild on replanning, membership, gate configuration or rate changes.
    pub fn new(
        channels: &[ScannerChannel],
        detector: &ClusterDetector,
        device_voice: VoiceSquelchMode,
    ) -> Result<Self, SelectionError> {
        let rate = detector.sample_rate_hz;
        // One IF block per detector callback. Even a silent narrow member
        // can increase the FFT stride for every channel in this window.
        let stride = detector.stride as u64;
        let warmup_budget = u64::from(NOISE_FLOOR_SETTLE_BLOCKS) * stride
            + samples(rate, POST_CALIBRATION_MS).max(stride);
        let mut dwell_ms = 0;
        let mut members = Vec::with_capacity(detector.activity.len());
        for entry in &detector.activity {
            let index = entry.channel_index;
            let channel = channels
                .get(index)
                .ok_or(SelectionError::InvalidMembership)?;
            dwell_ms = dwell_ms.max(channel.dwell_ms);
            members.push(Member::new(
                index,
                channel,
                rate,
                warmup_budget,
                device_voice,
            )?);
        }
        let dwell = samples(rate, f64::from(dwell_ms));
        Ok(Self {
            members,
            phase: Phase::Idle,
            clock: 0,
            dwell_until: dwell,
            dwell,
            settle: samples(rate, f64::from(SETTLE_MS)),
            confirm: samples(rate, f64::from(SETTLE_MS + PROVISIONAL_CONFIRM_MS)),
            interrupt: false,
            enabled: true,
            displaced: None,
            sweep_from: None,
            pinned: false,
            change: None,
        })
    }

    /// Finish active calls by default. Opting in allows a higher priority
    /// probe to temporarily mute a normal call while the path is in use.
    #[must_use]
    pub fn with_priority_interruption(mut self, enabled: bool) -> Self {
        self.interrupt = enabled;
        self
    }

    /// Discard all history at the same discontinuity as the detector.
    pub fn reset(&mut self) {
        self.phase = Phase::Idle;
        self.clock = 0;
        self.dwell_until = self.dwell;
        self.displaced = None;
        self.change = None;
        for member in &mut self.members {
            member.attempted = false;
            member.rejected = false;
        }
    }

    pub(super) fn start_sweep(&mut self, first: usize, skipped: impl Fn(usize) -> bool) {
        for (slot, member) in self.members.iter_mut().enumerate() {
            member.attempted = skipped(slot);
            // Range Search advances at its configured hang deadline even
            // when the receiver has a device-wide voice filter enabled.
            member.reply_budget = 0;
        }
        self.sweep_from = Some(first);
        self.pinned = false;
    }

    pub(crate) fn set_pin(&mut self, pin: bool) {
        self.pinned = pin;
    }

    pub(crate) fn skip(&mut self) {
        if let Some(slot) = self.phase.selected() {
            self.sweep_from = Some(slot + 1);
            self.pinned = false;
            self.phase = Phase::Idle;
            // Restart the dwell timer without clearing earlier skips
            // restored after a replan. Only advance begins a fresh pass.
            self.dwell_until = self.clock.saturating_add(self.dwell);
        }
    }

    /// Disable verification for dwell-only operation. Set this before
    /// the first frame if the IF gate is disabled.
    pub fn set_squelch_active(&mut self, active: bool) {
        if self.enabled != active {
            self.enabled = active;
            if active || self.selection().owner.is_some() {
                self.begin_dwell();
            }
            self.phase = Phase::Idle;
            self.displaced = None;
            for member in &mut self.members {
                member.rejected = false;
            }
        }
    }

    /// Consume one detector callback and the preceding selected path's
    /// gate report. Supply `None` if no fresh demodulated block is available.
    /// Missing reports mute the output. Only a measured closure starts
    /// hang, which then runs on the sample clock even across missing reports.
    /// Drop the block on error. An invalid frame cannot change ownership.
    /// The caller must discard stale reports on a source or tune change,
    /// even if the new snapshot reuses the same bookmark indices.
    pub fn update(
        &mut self,
        end_sample: u64,
        activity: &[ChannelActivity],
        gates: Option<GateReport>,
    ) -> Result<Selection, SelectionError> {
        self.check_frame(end_sample, activity, gates.as_ref())?;
        self.clock = end_sample;
        for (member, status) in self.members.iter_mut().zip(activity) {
            if !status.candidate {
                member.rejected = false;
            }
        }
        self.displaced = self
            .displaced
            .and_then(|old| old.track(self.clock, activity, &self.members));
        if gates
            .as_ref()
            .is_some_and(|g| g.carrier == Carrier::Disabled)
        {
            self.set_squelch_active(false);
        }
        self.step(activity, gates.as_ref());
        let mut result = self.selection();
        // A missing block cannot carry audio or establish a new gate edge.
        if gates.is_none() {
            result.audible = None;
        }
        if matches!(self.phase, Phase::Idle) && self.clock >= self.dwell_until {
            result.advance = true;
            if let Some(first) = &mut self.sweep_from {
                *first = 0;
            }
            self.begin_dwell();
        }
        Ok(result)
    }

    fn check_frame(
        &self,
        end_sample: u64,
        activity: &[ChannelActivity],
        gates: Option<&GateReport>,
    ) -> Result<(), SelectionError> {
        if end_sample <= self.clock {
            return Err(SelectionError::StaleFrame);
        }
        if activity.len() != self.members.len()
            || self
                .members
                .iter()
                .zip(activity)
                .any(|(m, a)| m.index != a.channel_index)
        {
            return Err(SelectionError::InvalidMembership);
        }
        if let Some(report) = gates
            && self.phase.selected().map(|slot| self.members[slot].index) != Some(report.index)
        {
            return Err(SelectionError::WrongPath);
        }
        Ok(())
    }

    fn selection(&self) -> Selection {
        let index = |slot: usize| self.members[slot].index;
        let selected = self.phase.selected().map(index);
        let owner = match self.phase {
            Phase::Probe(probe) => probe.held.map(|old| index(old.slot)),
            Phase::Pinned(_) => None,
            _ => selected,
        };
        Selection {
            selected,
            owner,
            audible: if matches!(self.phase, Phase::Listening(_)) {
                selected
            } else {
                None
            },
            hanging: matches!(self.phase, Phase::Hanging { .. }),
            advance: false,
        }
    }

    fn begin_dwell(&mut self) {
        self.dwell_until = self.clock.saturating_add(self.dwell);
        for member in &mut self.members {
            member.attempted = false;
        }
    }

    fn pick(&self, activity: &[ChannelActivity], priority_only: bool) -> Option<usize> {
        let eligible = |slot: usize| {
            let member = &self.members[slot];
            activity[slot].candidate && !member.rejected && !member.attempted
        };
        if let Some(first) = self.sweep_from {
            return (first..self.members.len()).find(|&slot| eligible(slot));
        }
        let priority = self
            .members
            .iter()
            .enumerate()
            .position(|(slot, member)| member.priority && eligible(slot));
        if priority_only || priority.is_some() {
            return priority;
        }
        self.displaced
            .map(|old| old.slot)
            .filter(|&slot| eligible(slot))
            .or_else(|| (0..self.members.len()).find(|&slot| eligible(slot)))
    }

    fn probe(&mut self, slot: usize, held: Option<Held>) {
        self.members[slot].attempted = true;
        self.phase = Phase::Probe(Probe {
            slot,
            since: self.clock,
            held,
            provisional: false,
        });
    }

    fn step(&mut self, activity: &[ChannelActivity], gates: Option<&GateReport>) {
        if !self.enabled {
            return;
        }
        match self.phase {
            Phase::Idle => {}
            Phase::Probe(probe) => self.verify(activity, gates, probe),
            Phase::Pinned(slot) => {
                // The VFO stayed tuned and settled through silence. A fresh
                // call still needs both RF and verified squelch.
                if activity[slot].candidate
                    && gates.is_some_and(|g| g.confirms(&self.members[slot]))
                {
                    self.phase = Phase::Listening(slot);
                }
            }
            Phase::Listening(slot) | Phase::Hanging { slot, .. } => {
                self.follow(slot, activity, gates);
            }
        }
        if matches!(self.phase, Phase::Idle)
            && let Some(slot) = self.pick(activity, false)
        {
            self.probe(slot, None);
        }
    }

    fn verify(
        &mut self,
        activity: &[ChannelActivity],
        gates: Option<&GateReport>,
        mut probe: Probe,
    ) {
        let slot = probe.slot;
        let age = self.clock - probe.since;
        probe.held = probe
            .held
            .and_then(|old| old.track(self.clock, activity, &self.members));
        let member = &self.members[slot];
        let returning = probe.held.is_some_and(|old| old.slot == slot);
        if (!activity[slot].candidate && !returning) || age > member.budget {
            self.reject(slot, probe.held, activity, gates);
            return;
        }
        // A carrier already latched during settling can be old IQ.
        // Require post-settle persistence before publishing the first hit.
        if let Some(gate) = gates {
            probe.provisional =
                gate.carrier == Carrier::Open && (probe.provisional || age <= self.settle);
        }
        if activity[slot].candidate
            && age >= self.settle
            && (!probe.provisional || age >= self.confirm)
            && gates.is_some_and(|g| g.confirms(member))
        {
            self.confirm(slot, probe.held);
        } else if age == member.budget {
            self.reject(slot, probe.held, activity, gates);
        } else {
            self.phase = Phase::Probe(probe);
        }
    }

    /// The check of `slot` has found a call. `held` was heard before it.
    fn confirm(&mut self, slot: usize, held: Option<Held>) {
        self.phase = Phase::Listening(slot);
        let returning = held.is_some_and(|old| old.slot == slot);
        let resumed = self.displaced.is_some_and(|old| old.slot == slot);
        if let Some(old) = held.filter(|old| old.slot != slot) {
            self.displaced = Some(old);
        } else if resumed {
            self.displaced = None;
        }
        let reason = if returning || resumed {
            ChangeReason::Returned
        } else {
            ChangeReason::Opened
        };
        self.note(slot, PathState::Listening, reason);
        self.begin_dwell();
    }

    fn reject(
        &mut self,
        slot: usize,
        held: Option<Held>,
        activity: &[ChannelActivity],
        gates: Option<&GateReport>,
    ) {
        let carrier = activity[slot].candidate;
        let reason = GateReport::unconfirmed(gates, carrier);
        self.note(slot, PathState::Searching, reason);
        self.members[slot].rejected = carrier;
        if let Some(old) = held.filter(|old| old.slot != slot) {
            // A failed interruption never hands ownership to the probe.
            // Reacquire the old path before routing either output again.
            self.probe(old.slot, Some(old));
        } else {
            self.phase = Phase::Idle;
        }
    }

    fn finish_hang(&mut self, slot: usize, rejected: bool) {
        if self.pinned {
            self.phase = Phase::Pinned(slot);
            return;
        }
        self.note(slot, PathState::Searching, ChangeReason::HangOver);
        if let Some(first) = &mut self.sweep_from {
            *first = slot + 1;
        }
        // A late reopening is a new call. Force a path boundary
        // even if this is the only active bookmark in the window.
        self.members[slot].attempted = true;
        self.members[slot].rejected = rejected;
        self.phase = Phase::Idle;
        self.dwell_until = self.clock;
    }

    fn follow(&mut self, slot: usize, activity: &[ChannelActivity], gates: Option<&GateReport>) {
        if gates.is_none() && matches!(self.phase, Phase::Listening(_)) {
            return;
        }
        let member = &self.members[slot];
        let open = gates.is_some_and(|g| g.confirms(member));
        let mut timer = match self.phase {
            Phase::Hanging { timer, .. } => timer,
            _ => Hang {
                since: self.clock,
                carrier_ended: false,
                reply_since: None,
                pending_at_deadline: false,
            },
        };
        if (!open || matches!(self.phase, Phase::Hanging { .. }))
            && timer.expired(self.clock, member, gates)
        {
            self.finish_hang(slot, !open && activity[slot].candidate);
            return;
        }
        match (open, self.phase) {
            (true, Phase::Hanging { .. }) => {
                self.note(slot, PathState::Listening, ChangeReason::Reply);
            }
            (false, Phase::Listening(_)) => {
                self.note(slot, PathState::Hanging, GateReport::lost(gates));
            }
            _ => {}
        }
        self.phase = if open {
            Phase::Listening(slot)
        } else {
            Phase::Hanging { slot, timer }
        };
        if open
            && self.interrupt
            && !self.members[slot].priority
            && let Some(next) = self.pick(activity, true)
        {
            self.note(next, PathState::Checking, ChangeReason::PriorityCheck);
            self.probe(
                next,
                Some(Held {
                    slot,
                    missing_since: None,
                }),
            );
        }
    }
}

#[cfg(test)]
mod tests;
