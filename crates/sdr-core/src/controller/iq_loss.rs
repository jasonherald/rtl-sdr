//! Session loss follows the producer. WAV gaps follow successful writes.
//! Never infer lost pairs from queue depth, timing or the size of a DSP read.
//!
//! The status reads no clock. Each caller passes the time, so a test
//! decides when an interval has passed.

use super::{DspState, DspToUi, mpsc};
use crate::messages::{IqLoss, IqRecordingSummary, SourceSelectionId};
use sdr_pipeline::source_manager::IqLossSnapshot;
use std::time::{Duration, Instant};

/// Reads the time for the loss status. The engine's is the system clock.
/// A test supplies its own, and so decides when an interval has passed.
pub(super) type Clock = fn() -> Instant;

/// An idle receiver's loss totals are read once in this interval.
pub(super) const IDLE_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// After the first report, a changed total is reported at most once in
/// this interval.
const REPORT_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct Status {
    source_id: SourceSelectionId,
    last: IqLoss,
    updated: Option<Instant>,
    sampled: Option<Instant>,
    recording: Recording,
}

impl Status {
    pub fn open(&mut self, source_id: SourceSelectionId, tx: &mpsc::Sender<DspToUi>, now: Instant) {
        *self = Self {
            source_id,
            sampled: Some(now),
            ..Default::default()
        };
        let _ = tx.send(DspToUi::IqLossChanged {
            source_id,
            lost: self.last,
        });
    }

    pub fn begin(&mut self, current: Option<IqLossSnapshot>) {
        self.recording = Recording {
            opened: current.unwrap_or_default().live,
            ..Default::default()
        };
    }

    pub fn written(&mut self, current: Option<IqLossSnapshot>) {
        if let Some(snapshot) = current {
            self.recording.first.get_or_insert(snapshot.read);
            self.recording.last = snapshot.read;
        }
    }

    /// Even an unchanged snapshot advances the idle sampling deadline.
    pub fn status_due(&self, now: Instant) -> bool {
        self.sampled
            .is_none_or(|at| now.saturating_duration_since(at) >= IDLE_SAMPLE_INTERVAL)
    }

    pub fn observe(
        &mut self,
        current: Option<IqLossSnapshot>,
        tx: &mpsc::Sender<DspToUi>,
        final_read: bool,
        now: Instant,
    ) {
        self.sampled = Some(now);
        let Some(snapshot) = current else {
            return;
        };
        let lost = snapshot.total();
        if lost == self.last {
            return;
        }
        // Report the first loss immediately, then at most once a second,
        // always flushing the exact totals on writer close and receiver stop.
        if !final_read
            && self
                .updated
                .is_some_and(|at| now.saturating_duration_since(at) < REPORT_INTERVAL)
        {
            return;
        }
        self.last = lost;
        self.updated = Some(now);
        tracing::warn!(
            driver = lost.driver,
            bridge = lost.bridge,
            "receiver lost IQ pairs"
        );
        let _ = tx.send(DspToUi::IqLossChanged {
            source_id: self.source_id,
            lost,
        });
    }
}

#[derive(Default)]
struct Recording {
    opened: IqLoss,
    first: Option<IqLoss>,
    last: IqLoss,
}

impl Recording {
    fn lost(&self, end: IqLossSnapshot) -> IqLoss {
        // A gap between two written blocks belongs to this WAV even if both
        // were queued before it opened. A gap before its first sample does not.
        let gaps = self.last.since(self.first.unwrap_or_default());
        // Include a final queue overrun since open. A driver total first
        // reported during a retune has no reliable position in this WAV.
        // A reader can see a block just before its marker is published.
        let tail = end.live.since(IqLoss {
            driver: end
                .queued
                .driver
                .max(self.opened.driver)
                .max(self.last.driver),
            bridge: end
                .queued
                .bridge
                .max(self.opened.bridge)
                .max(self.last.bridge),
        });
        IqLoss {
            driver: gaps.driver.saturating_add(tail.driver),
            bridge: gaps.bridge.saturating_add(tail.bridge),
        }
    }
}

pub(super) fn stop_recording(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    write_error: Option<String>,
) -> bool {
    let Some(writer) = state.recording.iq_writer.take() else {
        return false;
    };
    // Freeze the boundary before WAV finalization or receiver shutdown can
    // stall the DSP reader and cause unrelated queue overruns.
    let current = state.source.as_ref().and_then(|source| source.iq_loss());
    drop(writer);
    let now = (state.clock)();
    state.iq_loss.observe(current, tx, true, now);
    let summary = IqRecordingSummary {
        lost: state.iq_loss.recording.lost(current.unwrap_or_default()),
        write_error,
    };
    let _ = tx.send(DspToUi::IqRecordingStopped(summary));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: SourceSelectionId = SourceSelectionId(4);
    /// The shortest time that this clock can tell apart.
    const TICK: Duration = Duration::from_nanos(1);

    /// What a receiver reports that has lost `pairs` in its driver.
    fn driver_loss(pairs: u64) -> IqLossSnapshot {
        IqLossSnapshot {
            live: IqLoss {
                driver: pairs,
                bridge: 0,
            },
            ..Default::default()
        }
    }

    /// One tick before `interval` has passed since `start`.
    fn just_before(start: Instant, interval: Duration) -> Instant {
        start + interval.saturating_sub(TICK)
    }

    /// The driver totals that the status reported, oldest first. The
    /// first is the zero that `open` sends.
    fn reported(rx: &mpsc::Receiver<DspToUi>) -> Vec<u64> {
        rx.try_iter()
            .filter_map(|event| match event {
                DspToUi::IqLossChanged {
                    source_id: SOURCE,
                    lost,
                } => Some(lost.driver),
                _ => None,
            })
            .collect()
    }

    fn opened(now: Instant) -> (Status, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
        let (tx, rx) = mpsc::channel();
        let mut status = Status::default();
        status.open(SOURCE, &tx, now);
        (status, tx, rx)
    }

    #[test]
    fn a_clock_that_never_advances_reports_the_first_loss_and_the_final_total() {
        const READS: u64 = 5;
        let now = Instant::now();
        let (mut status, tx, rx) = opened(now);
        for pairs in 1..READS {
            status.observe(Some(driver_loss(pairs)), &tx, false, now);
        }
        status.observe(Some(driver_loss(READS)), &tx, true, now);
        assert_eq!(reported(&rx), [0, 1, READS]);
    }

    #[test]
    fn a_changed_total_is_reported_again_when_the_interval_has_passed() {
        let start = Instant::now();
        let (mut status, tx, rx) = opened(start);
        status.observe(Some(driver_loss(1)), &tx, false, start);
        let too_early = just_before(start, REPORT_INTERVAL);
        status.observe(Some(driver_loss(2)), &tx, false, too_early);
        status.observe(Some(driver_loss(3)), &tx, false, start + REPORT_INTERVAL);
        // The interval starts again at the report, not at the suppressed read.
        status.observe(
            Some(driver_loss(4)),
            &tx,
            false,
            too_early + REPORT_INTERVAL,
        );
        assert_eq!(reported(&rx), [0, 1, 3]);
    }

    #[test]
    fn an_idle_receiver_is_due_for_a_reading_once_in_each_interval() {
        let start = Instant::now();
        assert!(Status::default().status_due(start), "never read");
        let (mut status, tx, rx) = opened(start);
        assert!(!status.status_due(start));
        assert!(!status.status_due(just_before(start, IDLE_SAMPLE_INTERVAL)));
        let due = start + IDLE_SAMPLE_INTERVAL;
        assert!(status.status_due(due));
        // An unchanged total moves the deadline, and so does a receiver
        // that counts no loss.
        status.observe(Some(driver_loss(0)), &tx, false, due);
        assert!(!status.status_due(just_before(due, IDLE_SAMPLE_INTERVAL)));
        let next = due + IDLE_SAMPLE_INTERVAL;
        assert!(status.status_due(next));
        status.observe(None, &tx, false, next);
        assert!(!status.status_due(next));
        assert_eq!(reported(&rx), [0]);
    }
}
