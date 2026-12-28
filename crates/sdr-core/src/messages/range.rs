//! A fresh, bounded subscription for each Range Search request.
use super::SourceSelectionId;
use sdr_dsp::tone_detect::CtcssReading;
use sdr_scanner::range::{
    FrequencyGrid,
    sweep::{Status, Target, Visit},
};
use sdr_transcription::TranscriptChannel;
use sdr_types::DemodMode;
use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
};

use sdr_scanner::range::windows::{RangePlan, ReceiverGeometry, WindowError};

#[derive(Debug, thiserror::Error)]
pub enum RangePreflightError {
    #[error("Receiver unavailable")]
    Unavailable,
    #[error("Range Search needs a confirmed receiver sample rate")]
    Rate,
    #[error("Turn off direct sampling to search the RTL-SDR tuner range")]
    DirectSampling,
    #[error("Range Search needs a local Airspy or RTL-SDR with verified IQ")]
    Unverified,
    #[error("Cannot verify this tuner's frequency limits")]
    Limits,
    #[error(transparent)]
    Plan(#[from] WindowError),
    #[error("{0} Hz requires a tune inside a gap in this receiver's coverage")]
    Gap(u64),
}

/// Verified receiver snapshot for a UI preview. The controller repeats
/// preflight against live state on Start, even for an unchanged grid.
#[derive(Clone, Debug, PartialEq)]
pub struct RangeReceiver {
    pub geometry: ReceiverGeometry,
    pub center_hz: u64,
    pub bands: Vec<std::ops::RangeInclusive<u32>>,
    pub unavailable: Option<String>,
}

/// Keep the validated plan and its receiver snapshot inseparable. GTK can
/// display the count and hand the plan back without cloning its windows.
#[derive(Debug)]
pub struct RangePreview {
    pub(crate) receiver: RangeReceiver,
    pub(crate) plan: RangePlan,
}

impl RangePreview {
    pub fn window_count(&self) -> usize {
        self.plan.windows().len()
    }

    pub fn center_hz(&self) -> u64 {
        self.receiver.center_hz
    }
}

impl RangeReceiver {
    pub fn plan(
        self,
        grid: FrequencyGrid,
        locked: &BTreeSet<u64>,
    ) -> Result<RangePreview, RangePreflightError> {
        let plan = RangePlan::new(grid, self.geometry, locked, self.center_hz)?;
        validate_bands(&self.bands, &plan)?;
        Ok(RangePreview {
            receiver: self,
            plan,
        })
    }
}

pub(crate) fn validate_bands(
    bands: &[std::ops::RangeInclusive<u32>],
    plan: &RangePlan,
) -> Result<(), RangePreflightError> {
    if let Some(window) = plan
        .windows()
        .iter()
        .find(|w| !bands.iter().any(|b| b.contains(&w.tuner_hz)))
    {
        return Err(RangePreflightError::Gap(window.center_hz));
    }
    Ok(())
}

#[derive(Debug)]
pub struct RangeRequest {
    pub source_id: SourceSelectionId,
    /// Strictly increasing over the controller's lifetime.
    pub session: u64,
    /// Confirmed manual display frequency, before converter correction.
    pub center_hz: u64,
    pub grid: FrequencyGrid,
    pub locked: BTreeSet<u64>,
    /// Passive identification never gates or delays the call.
    pub identify_ctcss: bool,
    pub(crate) events: RangeOutput,
    pub(crate) preview: Option<RangePreview>,
}

#[derive(Debug)]
pub struct RangeEvent {
    pub source_id: SourceSelectionId,
    pub visit: Visit,
    pub kind: RangeEventKind,
}

#[derive(Debug)]
pub enum RangeEventKind {
    /// Tune confirmed. Settling is still in progress.
    Window {
        center_hz: u64,
        tuner_hz: u32,
        total: usize,
        first_hz: u64,
        last_hz: u64,
        effective_rate_hz: f64,
    },
    Status(Status),
    /// Persist this accepted exclusion even if the next tune fails.
    LockedOut(u64),
    HitStarted(RangeHit),
    HitEnded {
        target: Target,
        end_sample: u64,
        /// Exclusive end of the last open interval, before any silent hang.
        last_open_sample: u64,
        /// Operator or receiver ended the observation before normal release.
        interrupted: bool,
        /// Settled IQ pairs with audible audio, excluding hang and quiet Hold.
        active_samples: u64,
        /// Peak interval mean-square VFO output, in dB relative to unit
        /// complex amplitude, before demodulation, audio gain or mute.
        peak_if_dbfs: Option<f32>,
        tones: RangeTones,
    },
    Rejected(String),
    Failed(String),
    Empty,
    Stopped,
}

/// All sample boundaries are in settled, post-decimation IQ pairs from
/// the start of this visit. Target includes the original confirmation
/// interval's end, even when a verified opening is released later.
#[derive(Debug)]
pub struct RangeHit {
    pub target: Target,
    pub mode: DemodMode,
    pub bandwidth_hz: u32,
    pub start_sample: u64,
    /// The same allocation accompanies delayed recognition results.
    pub transcript: Arc<TranscriptChannel>,
}

/// Cumulative measurements for a confirmed call. This is a replaceable
/// preview only. `HitEnded` carries the authoritative final totals.
#[derive(Debug, Clone, Copy)]
pub struct RangeProgress {
    pub target: Target,
    pub active_samples: u64,
    pub last_open_sample: u64,
    pub peak_if_dbfs: Option<f32>,
    pub tones: RangeTones,
}

/// A reply can reuse a Target after a quiet interval. Keep its evidence
/// separate while preserving conflicts even when GTK skips preview updates.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RangeTones {
    pub latest: CtcssReading,
    pub observed: CtcssReading,
}

type Latest = Arc<Mutex<Option<RangeProgress>>>;

const CAPACITY: usize = 64;

#[derive(Debug)]
pub struct RangeEvents {
    latest: Latest,
    rx: mpsc::Receiver<RangeEvent>,
    pending: Arc<AtomicUsize>,
}

impl RangeEvents {
    /// One queue's worth of events, including the reserved slots for a final
    /// hit end, an accepted lockout and the terminal report.
    pub const MAX_BATCH: usize = CAPACITY + 3;

    /// A slow display never queues a backlog of intermediate measurements.
    pub fn take_progress(&self) -> Option<RangeProgress> {
        self.latest.try_lock().ok()?.take()
    }

    pub fn try_recv(&self) -> Result<RangeEvent, mpsc::TryRecvError> {
        let event = self.rx.try_recv()?;
        self.pending.fetch_sub(1, Ordering::Relaxed);
        Ok(event)
    }

    pub fn try_iter(&self) -> impl Iterator<Item = RangeEvent> + '_ {
        std::iter::from_fn(|| self.try_recv().ok())
    }
}

#[derive(Debug)]
pub(crate) struct RangeOutput {
    latest: Latest,
    tx: mpsc::SyncSender<RangeEvent>,
    pending: Weak<AtomicUsize>,
}

impl RangeRequest {
    /// Replay exactly the windows that the GTK preview handed to Start.
    #[cfg(feature = "test-support")]
    pub fn prepared_windows_for_test(
        &self,
    ) -> Option<&[sdr_scanner::range::windows::SearchWindow]> {
        self.preview.as_ref().map(|p| p.plan.windows())
    }

    /// Drive the actual session queue from an isolated UI test.
    #[cfg(feature = "test-support")]
    pub fn emit_for_test(&self, visit: Visit, kind: RangeEventKind) -> Result<(), &'static str> {
        self.events.send(RangeEvent {
            source_id: self.source_id,
            visit,
            kind,
        })
    }

    /// Exercise the coalesced measurements independently of call edges.
    #[cfg(feature = "test-support")]
    pub fn progress_for_test(&self, progress: RangeProgress) {
        self.events.progress(progress);
    }

    /// Require that the preview still describes this receiver on takeover.
    #[must_use]
    pub fn with_preview(mut self, preview: RangePreview) -> Self {
        self.preview = Some(preview);
        self
    }

    pub fn new(
        source_id: SourceSelectionId,
        session: u64,
        center_hz: u64,
        grid: FrequencyGrid,
        locked: BTreeSet<u64>,
    ) -> (Self, RangeEvents) {
        // An accepted exclusion must survive a full status queue, even
        // when a call ends and the following window fails to start.
        let (tx, rx) = mpsc::sync_channel(RangeEvents::MAX_BATCH);
        let pending = Arc::new(AtomicUsize::new(0));
        let latest = Arc::default();
        let events = RangeOutput {
            latest: Arc::clone(&latest),
            tx,
            pending: Arc::downgrade(&pending),
        };
        (
            Self {
                source_id,
                session,
                center_hz,
                grid,
                locked,
                identify_ctcss: true,
                events,
                preview: None,
            },
            RangeEvents {
                latest,
                rx,
                pending,
            },
        )
    }
}

const DISCONNECTED: &str = "Range Search subscriber disconnected";

impl RangeOutput {
    /// Never wait for GTK or consume a slot reserved for a lifecycle event.
    pub(crate) fn progress(&self, update: RangeProgress) {
        if let Ok(mut latest) = self.latest.try_lock() {
            *latest = Some(update);
        }
    }

    pub(crate) fn connected(&self) -> bool {
        self.pending.strong_count() != 0
    }

    pub(crate) fn send(&self, event: RangeEvent) -> Result<(), &'static str> {
        let pending = self.pending.upgrade().ok_or(DISCONNECTED)?;
        let reserved = matches!(
            event.kind,
            RangeEventKind::HitEnded { .. }
                | RangeEventKind::LockedOut(_)
                | RangeEventKind::Rejected(_)
                | RangeEventKind::Stopped
                | RangeEventKind::Empty
                | RangeEventKind::Failed(_)
        );
        if !reserved && pending.load(Ordering::Relaxed) >= CAPACITY {
            return Err("Range Search event queue full");
        }
        pending.fetch_add(1, Ordering::Relaxed);
        self.tx.try_send(event).map_err(|_| DISCONNECTED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdr_scanner::range::{RangeSettings, sweep::Phase};
    #[test]
    fn rejection_and_failure_can_always_follow_a_full_status_queue() {
        for kind in [
            RangeEventKind::Rejected("changed".into()),
            RangeEventKind::Failed("lost".into()),
        ] {
            let grid = RangeSettings::new(150_000_000, 150_000_000)
                .grid()
                .expect("grid");
            let source_id = SourceSelectionId(1);
            let (request, events) =
                RangeRequest::new(source_id, 1, 150_000_000, grid, BTreeSet::new());
            let visit = Visit {
                session: 1,
                serial: 0,
                window: 0,
            };
            let emit = |kind| {
                request.events.send(RangeEvent {
                    source_id,
                    visit,
                    kind,
                })
            };
            let status = Status {
                visit,
                phase: Phase::Searching,
                held: false,
                target: None,
            };
            for _ in 0..CAPACITY {
                assert!(emit(RangeEventKind::Status(status)).is_ok());
            }
            assert!(emit(RangeEventKind::Status(status)).is_err());
            assert!(emit(kind).is_ok());
            assert!(matches!(
                events.try_iter().last().map(|e| e.kind),
                Some(RangeEventKind::Rejected(_) | RangeEventKind::Failed(_))
            ));
        }
    }
}
