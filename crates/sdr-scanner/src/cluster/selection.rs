//! One receive path per tuned window. A detector nomination can request
//! the path, but only a verified channel can own audio or transcription.

use super::{ChannelActivity, ScanCluster};
use crate::{SETTLE_MS, ScannerChannel, scanner::PROVISIONAL_CONFIRM_MS};
use sdr_dsp::tone_detect::{CTCSS_MIN_HITS, CTCSS_WINDOW_MS, ctcss_tone_index};
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::RadioModule;
use sdr_radio::af_chain::CtcssMode;
use sdr_types::{DemodMode, NFM_MAX_BANDWIDTH, NFM_MIN_BANDWIDTH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SelectionError {
    #[error("Use the detector's finite positive sample rate")]
    InvalidRate,
    #[error("Expected a nonempty window in original bookmark order")]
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
    /// Only this channel can supply audio and transcript samples. Never
    /// replay the verification interval, even when it ends in success.
    pub audible: Option<usize>,
    /// One idle dwell completed. Rotate if another window exists. With
    /// a single window keep feeding the same stream without retuning.
    pub advance: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Carrier {
    Disabled,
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
}

impl GateReport {
    /// Use the live IF and AF chains. An absent voice override inherits
    /// the device gate, whereas an absent CTCSS tone explicitly means off.
    pub fn from_radio(index: usize, radio: &RadioModule) -> Self {
        let if_chain = radio.if_chain();
        let carrier = if !if_chain.squelch_active() {
            Carrier::Disabled
        } else if if_chain.squelch_ready() && if_chain.squelch_open() {
            Carrier::Open
        } else {
            Carrier::Closed
        };
        let af = radio.af_chain();
        let ctcss = af.ctcss_mode();
        Self {
            index,
            carrier,
            ctcss,
            voice: af.voice_squelch_mode(),
            audio_open: radio.current_mode() == DemodMode::Nfm
                && (ctcss == CtcssMode::Off || af.ctcss_sustained())
                && af.voice_squelch_open(),
        }
    }

    fn confirms(&self, member: &Member) -> bool {
        self.carrier == Carrier::Open
            && self.audio_open
            && self.ctcss == member.ctcss
            && member.voice == self.voice
    }
}

struct Member {
    index: usize,
    priority: bool,
    hang: u64,
    budget: u64,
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
        // Allow 50 auto-squelch startup blocks at the nominal 10 ms
        // cadence, plus voice integration and settling. A tone needs
        // consecutive full windows and may start in a partial one.
        let budget_ms = match ctcss {
            CtcssMode::Off => 750.0,
            CtcssMode::Tone(_) => {
                let windows = u32::try_from(CTCSS_MIN_HITS + 1).unwrap_or(u32::MAX);
                f64::from(CTCSS_WINDOW_MS) * f64::from(windows)
                    + f64::from(SETTLE_MS + PROVISIONAL_CONFIRM_MS)
            }
        };
        Ok(Self {
            index,
            priority: channel.priority > 0,
            hang: samples(rate, f64::from(channel.hang_ms)),
            budget: samples(rate, budget_ms),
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

#[derive(Clone, Copy)]
struct Probe {
    slot: usize,
    since: u64,
    held: Option<usize>,
    provisional: bool,
}

#[derive(Clone, Copy)]
enum Phase {
    Idle,
    Probe(Probe),
    Listening(usize),
    Hanging { slot: usize, since: u64 },
}

impl Phase {
    fn selected(self) -> Option<usize> {
        match self {
            Self::Idle => None,
            Self::Probe(Probe { slot, .. })
            | Self::Listening(slot)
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
    displaced: Option<usize>,
}

impl ClusterSelector {
    /// Use the detector's snapshot, window and effective IQ rate. Capture
    /// the device voice setting before applying any bookmark overrides.
    /// Rebuild on replanning, membership, gate configuration or rate changes.
    pub fn new(
        channels: &[ScannerChannel],
        cluster: &ScanCluster,
        sample_rate_hz: f64,
        device_voice: VoiceSquelchMode,
    ) -> Result<Self, SelectionError> {
        let rate = sample_rate_hz;
        if !rate.is_finite() || !(1.0..=f64::from(u32::MAX)).contains(&rate) {
            return Err(SelectionError::InvalidRate);
        }
        let indices = &cluster.channel_indices;
        if indices.is_empty() || !indices.windows(2).all(|pair| pair[0] < pair[1]) {
            return Err(SelectionError::InvalidMembership);
        }
        let mut dwell_ms = 0;
        let mut members = Vec::with_capacity(indices.len());
        for &index in indices {
            let channel = channels
                .get(index)
                .ok_or(SelectionError::InvalidMembership)?;
            dwell_ms = dwell_ms.max(channel.dwell_ms);
            members.push(Member::new(index, channel, rate, device_voice)?);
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
        for member in &mut self.members {
            member.attempted = false;
            member.rejected = false;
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
        self.displaced = self.displaced.filter(|&slot| activity[slot].candidate);
        if gates
            .as_ref()
            .is_some_and(|g| g.carrier == Carrier::Disabled)
        {
            self.set_squelch_active(false);
        }
        self.step(activity, gates.as_ref());
        let mut result = self.selection();
        if matches!(self.phase, Phase::Idle) && self.clock >= self.dwell_until {
            result.advance = true;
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
            Phase::Probe(probe) => probe.held.map(index),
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
        let priority = self
            .members
            .iter()
            .enumerate()
            .position(|(slot, member)| member.priority && eligible(slot));
        if priority_only || priority.is_some() {
            return priority;
        }
        self.displaced
            .filter(|&slot| eligible(slot))
            .or_else(|| (0..self.members.len()).find(|&slot| eligible(slot)))
    }

    fn probe(&mut self, slot: usize, held: Option<usize>) {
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
        probe.held = probe.held.filter(|&old| activity[old].candidate);
        let member = &self.members[slot];
        if !activity[slot].candidate || age > member.budget {
            self.reject(slot, probe.held, activity);
            return;
        }
        // A carrier already latched during settling can be old IQ.
        // Require post-settle persistence before publishing the first hit.
        if let Some(gate) = gates {
            probe.provisional =
                gate.carrier == Carrier::Open && (probe.provisional || age <= self.settle);
        }
        if age >= self.settle
            && (!probe.provisional || age >= self.confirm)
            && gates.is_some_and(|g| g.confirms(member))
        {
            self.phase = Phase::Listening(slot);
            if let Some(old) = probe.held.filter(|&old| old != slot) {
                self.displaced = Some(old);
            } else if self.displaced == Some(slot) {
                self.displaced = None;
            }
            self.begin_dwell();
        } else if age == member.budget {
            self.reject(slot, probe.held, activity);
        } else {
            self.phase = Phase::Probe(probe);
        }
    }

    fn reject(&mut self, slot: usize, held: Option<usize>, activity: &[ChannelActivity]) {
        self.members[slot].rejected = activity[slot].candidate;
        if let Some(old) = held.filter(|&old| old != slot) {
            // A failed interruption never hands ownership to the probe.
            // Reacquire the old path before routing either output again.
            self.probe(old, Some(old));
        } else {
            self.phase = Phase::Idle;
        }
    }

    fn follow(&mut self, slot: usize, activity: &[ChannelActivity], gates: Option<&GateReport>) {
        let open = gates.is_some_and(|g| g.confirms(&self.members[slot]));
        let hanging_since = match self.phase {
            Phase::Hanging { since, .. } => Some(since),
            _ if !open => Some(self.clock),
            _ => None,
        };
        if let Some(since) = hanging_since
            && self.clock - since >= self.members[slot].hang
        {
            // A late reopening is a new call. Force a path boundary
            // even if this is the only active bookmark in the window.
            self.members[slot].attempted = true;
            self.members[slot].rejected = !open && activity[slot].candidate;
            self.phase = Phase::Idle;
            self.dwell_until = self.clock;
            return;
        }
        self.phase = if open {
            Phase::Listening(slot)
        } else {
            Phase::Hanging {
                slot,
                since: hanging_since.unwrap_or(self.clock),
            }
        };
        if self.interrupt
            && !self.members[slot].priority
            && let Some(next) = self.pick(activity, true)
        {
            self.probe(next, Some(slot));
        }
    }
}

#[cfg(test)]
mod tests;
