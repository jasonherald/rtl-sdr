//! Which channel comes next, and the hop to it.

use std::collections::HashSet;

use super::{GateBudget, Phase, Scanner};
use crate::PRIORITY_CHECK_INTERVAL;
use crate::change::{ChangeReason, Pick};
use crate::channel::ScannerChannel;
use crate::commands::ScannerCommand;
use crate::events::SquelchState;
use crate::state::ScannerState;

/// Lowest `ScannerChannel::priority` value that counts as
/// "priority" for the priority-sweep logic. Channels at or above
/// this tier are pulled into the priority sub-list; below are
/// normal rotation. Single-tier in Phase 1 — `1` is the only
/// promoted value — but centralizing the threshold makes the
/// multi-tier #365 work a one-constant change.
const MIN_PRIORITY_TIER: u8 = 1;

impl Scanner {
    /// Begin or resume rotation from the current cursor. Emits
    /// Retune + `MuteAudio` + `ActiveChannelChanged` + `StateChanged`.
    /// Returns `EmptyRotation` if no scannable + unlocked channels
    /// exist, and transitions to Idle.
    pub(super) fn start_rotation(&mut self, reason: ChangeReason) -> Vec<ScannerCommand> {
        let Some((idx, pick)) = self.pick_next_channel() else {
            // No scannable channels available. An enabled scanner
            // with nothing to scan keeps the sink gated (same as the
            // `advance_rotation` empty branch, #759); disabling it
            // releases the mute.
            self.phase = Phase::Idle;
            return vec![
                ScannerCommand::EmptyRotation,
                ScannerCommand::MuteAudio(true),
                ScannerCommand::ActiveChannelChanged(None),
                ScannerCommand::state(ScannerState::Idle, reason),
            ];
        };
        self.enter_retuning(idx, pick, reason)
    }

    pub(super) fn stop_rotation(&mut self) -> Vec<ScannerCommand> {
        self.phase = Phase::Idle;
        vec![
            ScannerCommand::MuteAudio(false),
            ScannerCommand::ActiveChannelChanged(None),
            ScannerCommand::state(ScannerState::Idle, ChangeReason::Disabled),
        ]
    }

    /// Emit the retune command set for the given channel index
    /// and move to Retuning phase. Settle window initialized on
    /// the first `SampleTick` after entering Retuning (the sample
    /// rate isn't known here).
    fn enter_retuning(
        &mut self,
        idx: usize,
        pick: Pick,
        reason: ChangeReason,
    ) -> Vec<ScannerCommand> {
        let channel = &self.channels[idx];
        // Clear the latched squelch state — previous channel's
        // open/closed state is irrelevant post-retune, and samples
        // arriving during the new channel's settle window will
        // update the latch so the settle-expiry decision has the
        // right information.
        self.squelch = SquelchState::Closed;
        self.budget = GateBudget::new();
        self.phase = Phase::Retuning {
            target_idx: idx,
            us_until_settled: None, // seeded on first SampleTick
        };
        vec![
            ScannerCommand::Retune {
                freq_hz: channel.key.frequency_hz,
                demod_mode: channel.demod_mode,
                bandwidth: channel.bandwidth,
                ctcss: channel.ctcss,
                voice_squelch: channel.voice_squelch,
            },
            ScannerCommand::MuteAudio(true),
            ScannerCommand::ActiveChannelChanged(Some(channel.key.clone())),
            ScannerCommand::StateChanged {
                state: ScannerState::Retuning,
                reason,
                pick: Some(pick),
            },
        ]
    }

    /// Pick the next channel to scan given current cursor and
    /// priority-sweep state. Returns None if no scannable+unlocked
    /// channels exist.
    fn pick_next_channel(&mut self) -> Option<(usize, Pick)> {
        if self.channels.is_empty() {
            return None;
        }

        // Arm a priority sweep if hops since last sweep crossed
        // the threshold AND at least one unlocked priority
        // channel exists.
        if self.priority_sweep_visited.is_none()
            && self.hops_since_priority_sweep >= PRIORITY_CHECK_INTERVAL
            && self
                .channels
                .iter()
                .any(|c| c.priority >= MIN_PRIORITY_TIER && !self.locked_out.contains(&c.key))
        {
            self.priority_sweep_visited = Some(HashSet::new());
        }

        // --- Priority sweep path ---
        if self.priority_sweep_visited.is_some() {
            let chosen = self.scan_forward(|c| {
                c.priority >= MIN_PRIORITY_TIER
                    && !self.locked_out.contains(&c.key)
                    && !self
                        .priority_sweep_visited
                        .as_ref()
                        .is_some_and(|v| v.contains(&c.key))
            });
            if let Some(idx) = chosen {
                let key = self.channels[idx].key.clone();
                if let Some(visited) = self.priority_sweep_visited.as_mut() {
                    visited.insert(key);
                }
                // Deliberately leave `next_channel_idx` alone: a sweep is
                // an interruption of the normal rotation, which must
                // resume where it left off. Advancing the shared cursor
                // past the priority channel permanently starved every
                // normal channel between the interruption point and the
                // priority channel's successor. The visited set already
                // prevents re-picking within one sweep. Per #756.
                return Some((idx, Pick::PriorityCheck));
            }
            // Sweep exhausted — no more unvisited + unlocked priorities.
            self.priority_sweep_visited = None;
            self.hops_since_priority_sweep = 0;
            // Fall through to normal rotation.
        }

        // --- Normal rotation path ---
        if let Some(idx) =
            self.scan_forward(|c| c.priority == 0 && !self.locked_out.contains(&c.key))
        {
            let pick = self.advance_cursor_past(idx);
            // Only normal-rotation picks count toward the next
            // priority sweep. Fallback (any-unlocked) and sweep
            // picks do NOT — they don't represent "normal hops
            // seen between sweeps."
            self.hops_since_priority_sweep = self.hops_since_priority_sweep.saturating_add(1);
            return Some((idx, pick));
        }

        // --- Fallback: any unlocked channel (priority-only lists) ---
        if let Some(idx) = self.scan_forward(|c| !self.locked_out.contains(&c.key)) {
            let pick = self.advance_cursor_past(idx);
            // Deliberately NOT incrementing `hops_since_priority_sweep`
            // here: on a priority-only list there is no "normal
            // rotation" to count against, and arming another
            // sweep would be redundant (the fallback is already
            // visiting priorities) — could cause out-of-order
            // replay via sweep↔fallback mode flipping.
            return Some((idx, pick));
        }

        None
    }

    /// Scan `self.channels` starting at `next_channel_idx`, wrapping
    /// around once, returning the index of the first channel that
    /// satisfies `predicate`. Allocation-free; single pass.
    fn scan_forward<F>(&self, predicate: F) -> Option<usize>
    where
        F: Fn(&ScannerChannel) -> bool,
    {
        let n = self.channels.len();
        if n == 0 {
            return None;
        }
        (0..n)
            .map(|offset| (self.next_channel_idx + offset) % n)
            .find(|&idx| predicate(&self.channels[idx]))
    }

    /// Advance the absolute cursor past the just-picked index so
    /// the next `scan_forward` starts at the subsequent position
    /// (with wrap). Says whether that pick started a rotation.
    fn advance_cursor_past(&mut self, idx: usize) -> Pick {
        // The cursor is at the start after a wrap. A pick before it has
        // skipped what was left of the list.
        let wrapped = self.next_channel_idx == 0 || idx < self.next_channel_idx;
        self.next_channel_idx = (idx + 1) % self.channels.len().max(1);
        if wrapped {
            Pick::NewRotation
        } else {
            Pick::SameRotation
        }
    }

    pub(super) fn advance_rotation(&mut self, reason: ChangeReason) -> Vec<ScannerCommand> {
        if let Some((idx, pick)) = self.pick_next_channel() {
            self.enter_retuning(idx, pick, reason)
        } else {
            // The radio is still tuned to the channel we are leaving
            // (a lockout of the active channel lands here), so keep
            // the sink gated — un-gating played the locked-out
            // transmission while the UI showed no active channel
            // (#759). Disabling the scanner releases the mute.
            self.phase = Phase::Idle;
            vec![
                ScannerCommand::EmptyRotation,
                ScannerCommand::MuteAudio(true),
                ScannerCommand::ActiveChannelChanged(None),
                ScannerCommand::state(ScannerState::Idle, reason),
            ]
        }
    }
}
