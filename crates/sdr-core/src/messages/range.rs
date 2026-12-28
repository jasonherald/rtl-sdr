//! A fresh, bounded subscription for each Range Search request.
use super::SourceSelectionId;
use sdr_scanner::range::{
    FrequencyGrid,
    sweep::{Status, Target, Visit},
};
use sdr_transcription::TranscriptChannel;
use sdr_types::DemodMode;
use std::{
    collections::BTreeSet,
    sync::{
        Arc, Weak,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
};

#[derive(Debug)]
pub struct RangeRequest {
    pub source_id: SourceSelectionId,
    /// Strictly increasing over the controller's lifetime.
    pub session: u64,
    /// Confirmed manual display frequency, before converter correction.
    pub center_hz: u64,
    pub grid: FrequencyGrid,
    pub locked: BTreeSet<u64>,
    pub(crate) events: RangeOutput,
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
        /// Settled IQ pairs with audible audio, excluding hang and quiet Hold.
        active_samples: u64,
        /// Peak interval mean-square VFO output, in dB relative to unit
        /// complex amplitude, before demodulation, audio gain or mute.
        peak_if_dbfs: Option<f32>,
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

const CAPACITY: usize = 64;

#[derive(Debug)]
pub struct RangeEvents {
    rx: mpsc::Receiver<RangeEvent>,
    pending: Arc<AtomicUsize>,
}

impl RangeEvents {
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
    tx: mpsc::SyncSender<RangeEvent>,
    pending: Weak<AtomicUsize>,
}

impl RangeRequest {
    pub fn new(
        source_id: SourceSelectionId,
        session: u64,
        center_hz: u64,
        grid: FrequencyGrid,
        locked: BTreeSet<u64>,
    ) -> (Self, RangeEvents) {
        // Reserve space for the last hit end and the terminal failure.
        let (tx, rx) = mpsc::sync_channel(CAPACITY + 2);
        let pending = Arc::new(AtomicUsize::new(0));
        let events = RangeOutput {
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
                events,
            },
            RangeEvents { rx, pending },
        )
    }
}

const DISCONNECTED: &str = "Range Search subscriber disconnected";

impl RangeOutput {
    pub(crate) fn connected(&self) -> bool {
        self.pending.strong_count() != 0
    }

    pub(crate) fn send(&self, event: RangeEvent) -> Result<(), &'static str> {
        let pending = self.pending.upgrade().ok_or(DISCONNECTED)?;
        let terminal = matches!(
            event.kind,
            RangeEventKind::HitEnded { .. }
                | RangeEventKind::Stopped
                | RangeEventKind::Empty
                | RangeEventKind::Failed(_)
        );
        if !terminal && pending.load(Ordering::Relaxed) >= CAPACITY {
            return Err("Range Search event queue full");
        }
        pending.fetch_add(1, Ordering::Relaxed);
        self.tx.try_send(event).map_err(|_| DISCONNECTED)
    }
}
