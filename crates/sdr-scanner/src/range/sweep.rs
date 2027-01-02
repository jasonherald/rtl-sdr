//! Range Search order and operator controls. A visit starts with a request
//! for one preflighted window. The controller confirms the tune and discards
//! settling IQ before handing over a receiver. From then on the detector,
//! gate checks, opening audio and reply delay all use the same sample clock
//! as Cluster. There is no wall clock, bookmark list or hardware access here.

use super::{Direction, FrequencyGrid};
use crate::cluster::{ClusterBlock, ClusterReceiver, ReceiveError, Selection};
use sdr_types::Complex;
use std::collections::BTreeSet;

/// An acknowledgement or IQ block must match the whole visit, including
/// after wrapping to the same window of the same search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Visit {
    pub session: u64,
    pub serial: u64,
    pub window: usize,
}

/// Use this exact token from the UI snapshot. A new call on the same
/// frequency invalidates queued commands even if the VFO stayed pinned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub visit: Visit,
    pub frequency_hz: u64,
    pub first_end_sample: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Hold(Target),
    Resume(Target),
    Skip(Target),
    Lockout(Target),
    Stop { session: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Confirm the requested visit, then call [`RangeSweep::settled`].
    Tuning,
    Searching,
    Verifying,
    Listening,
    Waiting,
    /// Still tuned on Hold, but no longer in the preceding call.
    HeldQuiet,
    /// A lockout invalidated the plan. No more IQ until revalidated.
    NeedsPlan,
    /// Every point is locked out. Terminal, just like Stopped.
    Empty,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub visit: Visit,
    pub phase: Phase,
    pub held: bool,
    /// Includes the last call's target during a quiet Hold.
    pub target: Option<Target>,
}

impl Status {
    /// Speaker and transcript owner, including during the reply delay.
    pub fn owner(self) -> Option<Target> {
        self.target
            .filter(|_| matches!(self.phase, Phase::Listening | Phase::Waiting))
    }

    fn release(&mut self, phase: Phase) {
        self.phase = phase;
        self.target = None;
        self.held = false;
    }

    fn observe(&mut self, selection: Selection, sample: u64, frequencies: &[u64]) -> Update {
        let previous = self.owner();
        self.phase = if let Some(i) = selection.owner {
            let current =
                previous.filter(|t| t.visit == self.visit && t.frequency_hz == frequencies[i]);
            self.target = Some(current.unwrap_or(Target {
                visit: self.visit,
                frequency_hz: frequencies[i],
                first_end_sample: sample,
            }));
            if selection.hanging {
                Phase::Waiting
            } else {
                Phase::Listening
            }
        } else if self.held {
            Phase::HeldQuiet
        } else {
            self.target = None;
            if selection.selected.is_some() {
                Phase::Verifying
            } else {
                Phase::Searching
            }
        };
        self.update(previous)
    }

    fn update(self, previous: Option<Target>) -> Update {
        Update {
            status: self,
            retired: previous.filter(|&old| self.owner() != Some(old)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Update {
    pub status: Status,
    /// Present exactly once per call, whether it ended naturally or
    /// because of an operator command.
    pub retired: Option<Target>,
}

#[derive(Debug, thiserror::Error)]
pub enum SweepError {
    #[error("Expected each eligible frequency exactly once in search order")]
    InvalidPlan,
    #[error("Range Search visit has changed or is not ready")]
    WrongVisit,
    #[error("Receiver does not match the requested NFM search window")]
    WrongReceiver,
    #[error(transparent)]
    Receive(#[from] ReceiveError),
}

/// One session. Window membership is immutable between explicit plans.
/// A cursor moves past the owner within a window. Pending skips survive
/// a change of window boundaries until the next completed dwell.
pub struct RangeSweep {
    grid: FrequencyGrid,
    windows: Vec<Box<[u64]>>,
    lockouts: BTreeSet<u64>,
    status: Status,
    receiver: Option<ClusterReceiver>,
    // Replanning can move window seams. Resume by displayed Hz, never by
    // the old window or slot number.
    after: Option<u64>,
    first: usize,
    // A Skip must still sit out a dwell if a lockout causes an early wrap.
    skipped: BTreeSet<u64>,
}

fn checked_windows<'a>(
    grid: FrequencyGrid,
    windows: impl IntoIterator<Item = &'a [u64]>,
    lockouts: &BTreeSet<u64>,
) -> Result<Vec<Box<[u64]>>, SweepError> {
    if lockouts.iter().any(|&hz| !grid.contains_hz(hz)) {
        return Err(SweepError::InvalidPlan);
    }
    let mut expected = grid.centers().filter(|hz| !lockouts.contains(hz));
    let mut ordered = Vec::new();
    for window in windows {
        if window.is_empty() || window.iter().any(|&hz| expected.next() != Some(hz)) {
            return Err(SweepError::InvalidPlan);
        }
        ordered.push(Box::from(window));
    }
    if expected.next().is_some() {
        return Err(SweepError::InvalidPlan);
    }
    Ok(ordered)
}

impl RangeSweep {
    /// Supply a fresh session ID on every start and the ordered slices of
    /// displayed Hz from the receiver plan. An all-locked grid has no windows.
    pub fn new<'a>(
        session: u64,
        grid: FrequencyGrid,
        windows: impl IntoIterator<Item = &'a [u64]>,
        lockouts: &BTreeSet<u64>,
    ) -> Result<Self, SweepError> {
        let windows = checked_windows(grid, windows, lockouts)?;
        let phase = if windows.is_empty() {
            Phase::Empty
        } else {
            Phase::Tuning
        };
        Ok(Self {
            grid,
            windows,
            lockouts: lockouts.clone(),
            status: Status {
                visit: Visit {
                    session,
                    serial: 0,
                    window: 0,
                },
                phase,
                held: false,
                target: None,
            },
            receiver: None,
            after: None,
            first: 0,
            skipped: BTreeSet::new(),
        })
    }

    pub fn status(&self) -> Status {
        self.status
    }

    /// Whether the visit that is requested, or in progress, is the first of
    /// a pass through the grid. After a lockout the pass goes on.
    pub fn starts_pass(&self) -> bool {
        self.status.visit.window == 0 && self.after.is_none()
    }

    pub fn lockouts(&self) -> &BTreeSet<u64> {
        &self.lockouts
    }

    /// Call after tune acknowledgement and sample-time settling. Supply
    /// a receiver whose local indices are in the plan's search order.
    pub fn settled(
        &mut self,
        visit: Visit,
        mut receiver: ClusterReceiver,
    ) -> Result<(), SweepError> {
        if self.status.visit != visit || self.status.phase != Phase::Tuning {
            return Err(SweepError::WrongVisit);
        }
        if !receiver.start_sweep(
            self.grid.settings(),
            &self.windows[visit.window],
            self.first,
            &self.skipped,
        ) {
            return Err(SweepError::WrongReceiver);
        }
        self.receiver = Some(receiver);
        self.status.phase = Phase::Searching;
        Ok(())
    }

    /// Process settled IQ. Route PCM only according to `block.audible`.
    /// If the returned phase is Tuning, discard the rest of this read.
    /// A single window keeps its sample clock and never requests a retune.
    /// On a receiver error stop this session and discard its queued output.
    pub fn push(
        &mut self,
        visit: Visit,
        iq: &[Complex],
        mut emit: impl FnMut(Update, ClusterBlock<'_>),
    ) -> Result<Status, SweepError> {
        if self.status.visit != visit {
            return Err(SweepError::WrongVisit);
        }
        let receiver = self.receiver.as_mut().ok_or(SweepError::WrongVisit)?;
        let window = &self.windows[visit.window];
        let advance = receiver.push_until(iq, |block| {
            let update = self
                .status
                .observe(block.selection, block.end_sample, window);
            let advance = block.selection.advance;
            emit(update, block);
            if advance {
                self.skipped.clear();
                if self.windows.len() == 1 {
                    self.after = None;
                    return false;
                }
            }
            advance
        });
        let advance = advance.inspect_err(|_| {
            // The receiver resets on failure. Never accept a second sample
            // clock or reuse call identities before the caller issues Stop.
            self.receiver = None;
        })?;
        if advance {
            self.advance();
        }
        Ok(self.status)
    }

    fn advance(&mut self) {
        let current = self.status.visit.window;
        let next = (current + 1) % self.windows.len();
        self.after = if next == 0 {
            None
        } else {
            self.windows[current].last().copied()
        };
        self.request(next, 0);
    }

    fn request(&mut self, window: usize, first: usize) {
        self.receiver = None;
        self.status.visit.serial = self.status.visit.serial.wrapping_add(1);
        self.status.visit.window = window;
        self.status.release(Phase::Tuning);
        self.first = first;
    }

    fn can_unlock(&self) -> bool {
        if !self.skipped.is_empty() {
            return false;
        }
        match self.status.phase {
            Phase::Tuning => true,
            Phase::Searching => self.receiver.is_some() && self.after.is_none(),
            _ => false,
        }
    }

    /// Replace an invalidated plan after a lockout, or apply explicit
    /// unlocks at a quiet visit boundary. Never displace a call or probe.
    /// A stopped or empty session needs a new Start.
    pub fn replan<'a>(
        &mut self,
        visit: Visit,
        windows: impl IntoIterator<Item = &'a [u64]>,
        lockouts: &BTreeSet<u64>,
    ) -> Result<(), SweepError> {
        let allowed = if self.status.phase == Phase::NeedsPlan {
            lockouts == &self.lockouts
        } else {
            self.can_unlock() && lockouts.is_subset(&self.lockouts) && lockouts != &self.lockouts
        };
        if self.status.visit != visit || !allowed {
            return Err(SweepError::WrongVisit);
        }
        self.windows = checked_windows(self.grid, windows, lockouts)?;
        self.lockouts.clone_from(lockouts);
        if let Some(previous) = self.after {
            for (i, window) in self.windows.iter().enumerate() {
                let first = window.partition_point(|&hz| match self.grid.settings().direction {
                    Direction::Up => hz <= previous,
                    Direction::Down => hz >= previous,
                });
                if first < window.len() {
                    self.request(i, first);
                    return Ok(());
                }
            }
        }
        self.after = None;
        // The new first window may contain skipped channels alongside
        // eligible neighbors. Settling restores only those explicit skips.
        self.request(0, 0);
        Ok(())
    }

    fn pin(&mut self, value: bool) {
        if let Some(receiver) = &mut self.receiver {
            receiver.set_pin(value);
            self.status.held = value;
        }
    }

    /// Apply a command once. Ignore a stale session, retired target or
    /// redundant control. Persist only an accepted Lockout, never Skip.
    pub fn command(&mut self, command: Command) -> Option<Update> {
        let previous = self.status.owner();
        match command {
            Command::Stop { session } => {
                if session != self.status.visit.session
                    || matches!(self.status.phase, Phase::Stopped | Phase::Empty)
                {
                    return None;
                }
                self.receiver = None;
                self.status.release(Phase::Stopped);
            }
            Command::Hold(t) | Command::Resume(t) | Command::Skip(t) | Command::Lockout(t)
                if self.status.target != Some(t) || self.receiver.is_none() =>
            {
                return None;
            }
            Command::Hold(_) if self.status.held => return None,
            Command::Hold(_) => self.pin(true),
            Command::Resume(_) if !self.status.held => return None,
            Command::Resume(_) if self.status.phase == Phase::Listening => self.pin(false),
            Command::Skip(t) | Command::Resume(t) => {
                self.skipped.insert(t.frequency_hz);
                self.after = Some(t.frequency_hz);
                self.receiver.as_mut()?.skip();
                self.status.release(Phase::Searching);
            }
            Command::Lockout(t) => {
                self.after = Some(t.frequency_hz);
                self.lockouts.insert(t.frequency_hz);
                self.receiver = None;
                self.status
                    .release(if self.lockouts.len() == self.grid.count() as usize {
                        Phase::Empty
                    } else {
                        Phase::NeedsPlan
                    });
            }
        }
        Some(self.status.update(previous))
    }
}

#[cfg(test)]
mod tests;
