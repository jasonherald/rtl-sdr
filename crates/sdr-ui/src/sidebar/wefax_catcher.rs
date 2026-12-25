//! Pure WEFAX auto-catch state machine (epic/ticket #913).
//!
//! `tick()` takes the observable world in and returns [`Action`]s the UI
//! layer interprets. No GTK, no I/O — mirrors
//! [`super::satellites_recorder::AutoRecorder`]'s `State`/`Action`/`tick`
//! pattern so the transition logic stays unit-testable without a GTK
//! harness.
//!
//! ```text
//! Idle ──(enable)──▶ Scanning ──(fax_present)──▶ Locked ──(Imaging)──▶ Imaging
//!   ▲                   ▲                            │                    │
//!   │                   └──(false-lock timeout)───────┘                    │
//!   │                   └──(sustained presence loss mid-image)─────────────┘
//!   └──(disable, from any state)
//! ```
//!
//! `Locked` on chart-complete (`WefaxState::Stopped`) stays `Locked` on the
//! same channel rather than restarting a fresh scan rotation — the station
//! is very likely to send another chart on the same frequency shortly.

use sdr_core::messages::WefaxState;
use sdr_sat::channels_by_distance;
use sdr_sat::wefax_stations::is_active_at_minute;
use sdr_types::DemodMode;
use std::path::PathBuf;

/// Dwell (in ticks) per candidate channel while scanning.
pub const SCAN_DWELL_TICKS: u32 = 3;
/// Ticks a Locked channel may go without imaging before it's a false lock.
pub const LOCK_TIMEOUT_TICKS: u32 = 10;
/// Hard ceiling on ticks a channel may stay `Locked` without reaching
/// `Imaging`, *regardless* of whether presence still reads true. ~60 s at
/// the ~500 ms tick — comfortably longer than a ~20 s WEFAX phasing
/// sequence, so a genuinely-phasing chart still reaches `Imaging` first,
/// but a present-but-never-imaging lock (a steady birdie, or an in-band
/// carrier with no chart) can't hang the rotation forever.
pub const LOCK_MAX_TICKS: u32 = 120;
/// Ticks a Locked channel may stay without the decoder ever reaching
/// Phasing before it's treated as a carrier / non-preamble and the scan
/// advances. ~8 s at the ~500 ms tick — long enough for a real chart's
/// phasing preamble to drive the decoder to Phasing (it enters Phasing
/// after ~4 pulse lines ≈ 2 s), short enough not to camp on a steady
/// carrier for the full `LOCK_MAX_TICKS` ceiling (#914).
pub const IDLE_LOCK_TIMEOUT_TICKS: u32 = 16;
/// Ticks of *continuous* presence loss during `Imaging` before it's treated
/// as a real signal loss rather than a brief subcarrier dip (e.g. over a
/// blank/white image region) and falls back to `Scanning`. A single missed
/// tick must NOT abort an in-progress chart — that's the exact output this
/// feature exists to produce.
pub const IMAGING_LOSS_TICKS: u32 = 5;

/// Which station(s) to scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum StationChoice {
    /// Scan scheduled channels first, nearest station first within each group.
    #[default]
    Auto,
    /// Restrict the rotation to a single named station.
    Pinned(&'static str),
}

/// A snapshot of the user's tune, restored when the catcher stops.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedTune {
    /// A manual Airspy tune can still be awaiting its DSP reply at enable.
    pub airspy_request: Option<crate::state::AirspyRequest>,
    /// The RF center frequency the user was tuned to before auto-catch.
    pub center_hz: f64,
    /// The user's demod mode, stored as the domain enum directly so the
    /// pure state machine stays decoupled from the header dropdown's
    /// index presentation.
    pub demod_mode: DemodMode,
    /// The user's channel bandwidth (Hz), restored after the demod mode
    /// so `SetDemodMode`'s default-bandwidth reset doesn't clobber it.
    pub bandwidth_hz: f64,
    /// A centre-frequency tune zeroes any manually dragged VFO offset.
    pub vfo_offset_hz: f64,
}

impl SavedTune {
    pub(crate) fn reject_airspy_tune(&mut self, id: u64, center_hz: f64, offset_hz: f64) {
        if let Some(offset_hz) = self
            .airspy_request
            .and_then(|r| r.restored_offset(id, offset_hz))
        {
            self.airspy_request = None;
            self.center_hz = center_hz;
            self.vfo_offset_hz = offset_hz;
        }
    }
}

impl Default for SavedTune {
    fn default() -> Self {
        Self {
            airspy_request: None,
            center_hz: 0.0,
            demod_mode: DemodMode::Wfm,
            bandwidth_hz: 0.0,
            vfo_offset_hz: 0.0,
        }
    }
}

/// One scan candidate = a station's single channel.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    /// The station this candidate channel belongs to.
    pub station: &'static str,
    /// The candidate's RF frequency, Hz.
    pub freq_hz: u64,
}

/// Inputs to one tick.
pub struct TickCtx {
    /// Whether auto-catch is toggled on.
    pub enabled: bool,
    /// Which station(s) to scan.
    pub choice: StationChoice,
    /// User's latitude, for nearest-station ranking.
    pub user_lat: f64,
    /// User's longitude, for nearest-station ranking.
    pub user_lon: f64,
    /// Minute-of-day UTC, for schedule checks (ticks are sample-free).
    pub now_min: u16,
    /// The decoder's current phase.
    pub wefax_state: WefaxState,
    /// Whether the fax subcarrier presence detector currently sees signal.
    pub fax_present: bool,
    /// The user's tune to restore when auto-catch stops.
    pub saved_tune: SavedTune,
}

/// Actions the UI layer interprets.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Tune to this RF frequency (Hz) in WEFAX mode.
    Tune(u64),
    /// Reset the WEFAX decoder state.
    ResetDecoder,
    /// Open the live WEFAX viewer window.
    OpenViewer,
    /// Save the completed chart. The interpret layer fills the real path;
    /// the pure machine emits an empty [`PathBuf`] as a placeholder.
    SavePng(PathBuf),
    /// Restore the user's tune from before auto-catch ran.
    RestoreTune(SavedTune),
    /// Show an informational toast.
    Toast(String),
}

/// The catcher's current phase.
#[derive(Clone, Debug)]
pub enum CatcherState {
    /// Auto-catch is off.
    Idle,
    /// Rotating through candidate channels looking for a fax subcarrier.
    Scanning {
        /// The rotation, built once when scanning starts.
        candidates: Vec<Candidate>,
        /// Index of the channel currently tuned.
        idx: usize,
        /// Ticks spent dwelling on the current channel so far.
        dwell: u32,
        /// The user's tune, to restore on disable.
        saved: SavedTune,
    },
    /// Presence detected on a channel; waiting to confirm it's a real chart.
    Locked {
        /// The scan rotation, carried through so a false lock can resume
        /// at the NEXT candidate rather than restarting at index 0.
        candidates: Vec<Candidate>,
        /// Index (into `candidates`) of the locked channel.
        idx: usize,
        /// The channel that's locked (== `candidates[idx]`).
        cand: Candidate,
        /// Ticks spent locked without entering `Imaging`.
        waited: u32,
        /// The user's tune, to restore on disable.
        saved: SavedTune,
        /// Whether the decoder has reached `WefaxState::Phasing` at any
        /// point since this lock began. A real chart's phasing preamble
        /// drives the decoder there within a few seconds; a steady carrier
        /// or a mid-chart tune with no preamble never does. Once true, the
        /// lock is held toward [`LOCK_MAX_TICKS`] instead of the much
        /// shorter [`IDLE_LOCK_TIMEOUT_TICKS`] (#914).
        saw_phasing: bool,
    },
    /// The decoder is actively assembling a chart.
    Imaging {
        /// The scan rotation, carried through so a sustained presence loss
        /// mid-image can resume at the NEXT candidate, not index 0.
        candidates: Vec<Candidate>,
        /// Index (into `candidates`) of the channel being imaged.
        idx: usize,
        /// The channel being imaged (== `candidates[idx]`).
        cand: Candidate,
        /// The user's tune, to restore on disable.
        saved: SavedTune,
        /// Ticks of continuous presence loss seen so far (debounced against
        /// [`IMAGING_LOSS_TICKS`] before falling back to `Scanning`).
        lost: u32,
    },
}

/// Bundles `Locked`'s two progress fields into one `on_locked` parameter,
/// keeping the method under clippy's `too_many_arguments` limit.
#[derive(Clone, Copy)]
struct LockProgress {
    /// Ticks spent locked without entering `Imaging`.
    waited: u32,
    /// Whether the decoder has reached `WefaxState::Phasing` since this
    /// lock began (mirrors `CatcherState::Locked`'s field of the same
    /// name).
    saw_phasing: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanMode {
    Continuous,
    Once,
    Tuning,
    /// Keep the return tune available for correction until the pending
    /// scan reply, without starting a dwell or visiting another channel.
    Cancelling {
        original_id: u64,
    },
    /// The replacement can still change the satellite return channel
    /// even when the first scan request never moved the receiver.
    AwaitingManual {
        original_id: u64,
        moved: bool,
    },
    /// Wait until the satellite request settles. An accepted pass takes
    /// the snapshot, a rejected pass leaves it here for the next tick.
    Interrupted,
    /// The DSP delivered a chart between ticks. Its Stopped phase
    /// can already have returned to Idle by the next tick.
    ChartReceived,
}

/// The scan request matched by a DSP reply, before advancing the catcher.
pub(crate) struct LiveTune {
    pub freq_hz: u64,
    pub first: bool,
    pub cancelled_from: Option<u64>,
}

/// The pure WEFAX auto-catch state machine.
pub struct WefaxCatcher {
    state: CatcherState,
    mode: ScanMode,
    tune_id: u64,
}

impl WefaxCatcher {
    /// Create a new, idle catcher.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: CatcherState::Idle,
            mode: ScanMode::Continuous,
            tune_id: 0,
        }
    }

    /// Limit the next rotation to a single search and at most one chart.
    pub(crate) fn scan_once(&mut self) {
        self.mode = ScanMode::Once;
    }

    pub(crate) fn is_single_pass(&self) -> bool {
        self.mode != ScanMode::Continuous
    }

    /// A cancelled pass can still have a reply in the GTK queue.
    pub(crate) fn begin_live_tune(&mut self) -> u64 {
        self.tune_id = self.tune_id.wrapping_add(1);
        self.mode = ScanMode::Tuning;
        self.tune_id
    }

    pub(crate) fn is_cancelling(&self) -> bool {
        matches!(
            self.mode,
            ScanMode::Cancelling { .. } | ScanMode::AwaitingManual { .. }
        )
    }

    pub(crate) fn await_manual_tune(&mut self, original_id: u64, moved: bool) {
        self.mode = ScanMode::AwaitingManual { original_id, moved };
    }

    /// If a manual replacement is pending, did the scan move the receiver?
    pub(crate) fn pending_manual_restore(&self) -> Option<bool> {
        match self.mode {
            ScanMode::AwaitingManual { moved, .. } => Some(moved),
            _ => None,
        }
    }

    /// Any accepted replacement retires the fallback, even when a later
    /// request is still pending. Match the wrapping IDs from `dispatch_tune`.
    pub(crate) fn accepts_override(&self, id: u64, latest: u64) -> bool {
        let ScanMode::AwaitingManual { original_id, .. } = self.mode else {
            return false;
        };
        (1..=latest.wrapping_sub(original_id)).contains(&id.wrapping_sub(original_id))
    }

    /// The DSP replies in order. By the time it answers the scan request,
    /// GTK will have received any correction to the saved Airspy tune.
    pub(crate) fn defer_cancel(&mut self, request_id: u64) -> bool {
        if self.mode == ScanMode::Tuning
            && let CatcherState::Scanning { saved, .. } = &self.state
            && saved.airspy_request.is_some_and(|r| r.id == request_id)
        {
            self.mode = ScanMode::Cancelling {
                original_id: request_id,
            };
        }
        self.is_cancelling()
    }

    /// Consume only the current request. A late reply cannot cancel a new scan.
    pub(crate) fn finish_live_tune(&mut self, id: u64) -> Option<LiveTune> {
        if id != self.tune_id {
            return None;
        }
        let cancelled_from = match self.mode {
            ScanMode::Tuning => None,
            ScanMode::Cancelling { original_id } => Some(original_id),
            _ => return None,
        };
        let CatcherState::Scanning {
            candidates, idx, ..
        } = &self.state
        else {
            return None;
        };
        let tune = LiveTune {
            freq_hz: candidates[*idx].freq_hz,
            first: *idx == 0,
            cancelled_from,
        };
        self.mode = ScanMode::Once;
        Some(tune)
    }

    pub(crate) fn needs_live_signal(&self) -> bool {
        self.mode == ScanMode::Once
    }

    pub(crate) fn defer_restore(&mut self) {
        self.mode = ScanMode::Interrupted;
    }

    /// The owned image has already been dispatched to the save queue.
    /// Ignore completions from a previous tune while still searching.
    pub(crate) fn chart_received(&mut self) {
        if self.mode == ScanMode::Once
            && matches!(
                self.state,
                CatcherState::Locked { .. } | CatcherState::Imaging { .. }
            )
        {
            self.mode = ScanMode::ChartReceived;
        }
    }

    /// Once scanning starts the catcher owns a copy of the return tune.
    pub(crate) fn saved_tune_mut(&mut self) -> Option<&mut SavedTune> {
        match &mut self.state {
            CatcherState::Idle => None,
            CatcherState::Scanning { saved, .. }
            | CatcherState::Locked { saved, .. }
            | CatcherState::Imaging { saved, .. } => Some(saved),
        }
    }

    /// The catcher's current state.
    #[must_use]
    pub fn state(&self) -> &CatcherState {
        &self.state
    }

    /// Test-only: drive the catcher directly into `Imaging` so callers
    /// (e.g. `AppState::is_recording`'s table test) can exercise the
    /// "chart in flight" branch without replaying a full tick sequence.
    #[cfg(test)]
    pub(crate) fn force_imaging_for_test(&mut self) {
        let cand = Candidate {
            station: "TEST",
            freq_hz: 4_000_000,
        };
        self.state = CatcherState::Imaging {
            candidates: vec![cand.clone()],
            idx: 0,
            cand,
            saved: SavedTune::default(),
            lost: 0,
        };
    }

    /// Advance the state machine by one tick, returning the actions the
    /// caller should interpret.
    // `ctx` is taken by value per the documented public interface (Task 6
    // constructs a fresh `TickCtx` each tick and hands over ownership);
    // internally it's only ever borrowed, which clippy's pedantic
    // `needless_pass_by_value` otherwise flags.
    #[allow(clippy::needless_pass_by_value)]
    pub fn tick(&mut self, ctx: TickCtx) -> Vec<Action> {
        // Disable from any active state -> restore + Idle.
        if !ctx.enabled {
            return self.go_idle();
        }
        if self.mode == ScanMode::Tuning || self.is_cancelling() {
            return Vec::new();
        }
        if matches!(self.mode, ScanMode::ChartReceived | ScanMode::Interrupted) {
            let mut actions = vec![Action::ResetDecoder];
            actions.extend(self.go_idle());
            return actions;
        }
        match std::mem::replace(&mut self.state, CatcherState::Idle) {
            CatcherState::Idle => self.on_idle(&ctx),
            CatcherState::Scanning {
                candidates,
                idx,
                dwell,
                saved,
            } => self.on_scanning(&ctx, candidates, idx, dwell, saved),
            CatcherState::Locked {
                candidates,
                idx,
                cand,
                waited,
                saved,
                saw_phasing,
            } => self.on_locked(
                &ctx,
                candidates,
                idx,
                cand,
                saved,
                LockProgress {
                    waited,
                    saw_phasing,
                },
            ),
            CatcherState::Imaging {
                candidates,
                idx,
                cand,
                saved,
                lost,
            } => self.on_imaging(&ctx, candidates, idx, cand, saved, lost),
        }
    }

    // --- per-state helpers (each ≤ ~44 NLOC) ---

    /// Release the receiver immediately, even between timer ticks. At a
    /// satellite handoff the recorder takes over restoration at LOS.
    pub(crate) fn release_tune(&mut self) -> Option<SavedTune> {
        self.mode = ScanMode::Continuous;
        match std::mem::replace(&mut self.state, CatcherState::Idle) {
            CatcherState::Idle => None,
            CatcherState::Scanning { saved, .. }
            | CatcherState::Locked { saved, .. }
            | CatcherState::Imaging { saved, .. } => Some(saved),
        }
    }

    fn go_idle(&mut self) -> Vec<Action> {
        self.release_tune()
            .map(Action::RestoreTune)
            .into_iter()
            .collect()
    }

    /// Rank scheduled frequencies first. The stable sort keeps distance and
    /// catalog order within each group. Keep the rest for off-schedule fax.
    fn build_candidates(ctx: &TickCtx) -> Vec<Candidate> {
        let mut channels = channels_by_distance(ctx.user_lat, ctx.user_lon);
        if let StationChoice::Pinned(name) = ctx.choice {
            channels.retain(|&(station, _, _)| station == name);
        }
        channels.sort_by_key(|(_, channel, _)| !is_active_at_minute(channel, ctx.now_min));
        channels
            .into_iter()
            .map(|(station, channel, _)| Candidate {
                station,
                freq_hz: channel.freq_hz,
            })
            .collect()
    }

    /// Enter `Scanning` fresh, snapshotting `ctx.saved_tune` as the tune to
    /// restore later. Only called when the *previous* state was `Idle`
    /// (i.e. a real user-facing enable) — internal resume-scanning paths
    /// use [`Self::resume_next_candidate`] instead, to preserve the tune already
    /// captured at the original enable.
    fn on_idle(&mut self, ctx: &TickCtx) -> Vec<Action> {
        self.start_scanning(ctx, ctx.saved_tune.clone())
    }

    /// Resume scanning at the NEXT candidate in the SAME rotation,
    /// preserving a `saved` tune already captured by an earlier state
    /// (false-lock timeout, lock hard-ceiling, or presence loss during
    /// `Imaging`). Advancing past the offending channel — rather than
    /// rebuilding from index 0 via [`Self::start_scanning`] — stops a
    /// persistently-interfering early candidate from starving all later
    /// ones by re-locking itself every rotation.
    fn resume_next_candidate(
        &mut self,
        ctx: &TickCtx,
        candidates: Vec<Candidate>,
        idx: usize,
        saved: SavedTune,
    ) -> Vec<Action> {
        // Re-read the timetable and station choice once per rotation,
        // without interrupting a live lock or abandoning the saved tune.
        let next = idx + 1;
        if next == candidates.len() {
            if self.is_single_pass() {
                self.mode = ScanMode::Continuous;
                return vec![
                    Action::ResetDecoder,
                    Action::RestoreTune(saved),
                    Action::Toast("No chart decoded during this scan".into()),
                ];
            }
            return self.start_scanning(ctx, saved);
        }
        let cand = candidates[next].clone();
        self.state = CatcherState::Scanning {
            candidates,
            idx: next,
            dwell: 0,
            saved,
        };
        Self::tune_actions(&cand)
    }

    fn start_scanning(&mut self, ctx: &TickCtx, saved: SavedTune) -> Vec<Action> {
        let candidates = Self::build_candidates(ctx);
        if candidates.is_empty() {
            self.mode = ScanMode::Continuous;
            self.state = CatcherState::Idle;
            return vec![Action::Toast("No receivable WEFAX stations".into())];
        }
        let first = candidates[0].clone();
        self.state = CatcherState::Scanning {
            candidates,
            idx: 0,
            dwell: 0,
            saved,
        };
        Self::tune_actions(&first)
    }

    fn tune_actions(c: &Candidate) -> Vec<Action> {
        vec![Action::ResetDecoder, Action::Tune(c.freq_hz)]
    }

    fn on_scanning(
        &mut self,
        ctx: &TickCtx,
        candidates: Vec<Candidate>,
        idx: usize,
        dwell: u32,
        saved: SavedTune,
    ) -> Vec<Action> {
        if ctx.fax_present {
            let cand = candidates[idx].clone();
            self.state = CatcherState::Locked {
                candidates,
                idx,
                cand,
                waited: 0,
                saved,
                saw_phasing: false,
            };
            return Vec::new();
        }
        if dwell + 1 >= SCAN_DWELL_TICKS {
            return self.resume_next_candidate(ctx, candidates, idx, saved);
        }
        self.state = CatcherState::Scanning {
            candidates,
            idx,
            dwell: dwell + 1,
            saved,
        };
        Vec::new()
    }

    fn on_locked(
        &mut self,
        ctx: &TickCtx,
        candidates: Vec<Candidate>,
        idx: usize,
        cand: Candidate,
        saved: SavedTune,
        progress: LockProgress,
    ) -> Vec<Action> {
        let LockProgress {
            waited,
            saw_phasing,
        } = progress;
        if matches!(ctx.wefax_state, WefaxState::Imaging) {
            self.state = CatcherState::Imaging {
                candidates,
                idx,
                cand,
                saved,
                lost: 0,
            };
            return vec![Action::OpenViewer];
        }
        let saw_phasing = saw_phasing || matches!(ctx.wefax_state, WefaxState::Phasing);
        // A real chart's phasing preamble drives the decoder to Phasing
        // within a few seconds; hold toward the full LOCK_MAX_TICKS ceiling
        // once that's been observed. Otherwise (steady carrier, or a
        // mid-chart tune with no preamble) rescan much faster.
        let limit = if saw_phasing {
            LOCK_MAX_TICKS
        } else {
            IDLE_LOCK_TIMEOUT_TICKS
        };
        if waited + 1 >= limit || (!ctx.fax_present && waited + 1 >= LOCK_TIMEOUT_TICKS) {
            // Advance past it so it can't hang forever, preserving the
            // originally captured tune.
            return self.resume_next_candidate(ctx, candidates, idx, saved);
        }
        self.state = CatcherState::Locked {
            candidates,
            idx,
            cand,
            waited: waited + 1,
            saved,
            saw_phasing,
        };
        Vec::new()
    }

    fn on_imaging(
        &mut self,
        ctx: &TickCtx,
        candidates: Vec<Candidate>,
        idx: usize,
        cand: Candidate,
        saved: SavedTune,
        lost: u32,
    ) -> Vec<Action> {
        if matches!(ctx.wefax_state, WefaxState::Stopped) {
            // Chart complete: save; STAY on this working channel (->
            // Locked, waiting for the next chart on the same frequency).
            // This channel already proved itself real (a chart just
            // finished), so hold it toward the full LOCK_MAX_TICKS ceiling
            // for the next chart rather than the short idle timeout.
            self.state = CatcherState::Locked {
                candidates,
                idx,
                cand,
                waited: 0,
                saved,
                saw_phasing: true,
            };
            return vec![Action::SavePng(PathBuf::new())];
        }
        if !ctx.fax_present {
            // Debounce: a brief subcarrier dip (e.g. over a blank/white
            // image region) must not abort an in-progress chart. Only a
            // *sustained* loss falls back to scanning — at the NEXT
            // candidate, not a fresh index-0 rotation.
            if lost + 1 >= IMAGING_LOSS_TICKS {
                return self.resume_next_candidate(ctx, candidates, idx, saved);
            }
            self.state = CatcherState::Imaging {
                candidates,
                idx,
                cand,
                saved,
                lost: lost + 1,
            };
            return Vec::new();
        }
        self.state = CatcherState::Imaging {
            candidates,
            idx,
            cand,
            saved,
            lost: 0,
        };
        Vec::new()
    }
}

impl Default for WefaxCatcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests;
