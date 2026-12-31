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
    earlier: Earlier,
}

/// What the receivers lost that this session has replaced, as Retry
/// replaces an `rtl_tcp` client. A receiver counts from zero, and the
/// session and an open WAV go on.
#[derive(Clone, Copy, Default)]
struct Earlier {
    /// Loss that had a position. A replaced receiver goes with its queue,
    /// so all of it precedes every sample of the next receiver.
    placed: IqLoss,
    unplaced_driver: u64,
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

    /// The receiver's count as the session's: with what the receivers
    /// before it lost.
    fn session(&self, current: Option<IqLossSnapshot>) -> Option<IqLossSnapshot> {
        let Earlier {
            placed,
            unplaced_driver,
        } = self.earlier;
        current.map(|now| IqLossSnapshot {
            live: now.live.plus(placed),
            unplaced_driver: now.unplaced_driver.saturating_add(unplaced_driver),
            queued: now.queued.plus(placed),
            read: now.read.plus(placed),
        })
    }

    /// What the session has lost so far, for a receiver that counts it.
    pub fn total(&self, current: Option<IqLossSnapshot>) -> Option<IqLoss> {
        self.session(current).map(IqLossSnapshot::total)
    }

    /// Call for a receiver that has stopped and that another replaces in
    /// this session, with its final count. The exact total is reported.
    pub fn carry(
        &mut self,
        ended: Option<IqLossSnapshot>,
        tx: &mpsc::Sender<DspToUi>,
        now: Instant,
    ) {
        self.observe(ended, tx, true, now);
        if let Some(total) = self.session(ended) {
            self.earlier = Earlier {
                placed: total.live,
                unplaced_driver: total.unplaced_driver,
            };
        }
    }

    pub fn begin(&mut self, current: Option<IqLossSnapshot>) {
        self.recording = Recording {
            opened: self.session(current).unwrap_or_default().live,
            ..Default::default()
        };
    }

    /// Call for each block that the open WAV has received, with the
    /// receiver's loss count and its continuity marker at that read.
    pub fn written(&mut self, current: Option<IqLossSnapshot>, segment: Option<u64>) {
        if let Some(snapshot) = self.session(current) {
            self.recording.first.get_or_insert(snapshot.read);
            self.recording.last = snapshot.read;
        }
        self.recording.mark(segment);
    }

    /// Places where the open WAV may lack samples that no count covers.
    fn possible_gaps(&self) -> u64 {
        self.recording.possible_gaps
    }

    /// What the open WAV has lost, when its receiver's count is `end`.
    fn recorded(&self, end: Option<IqLossSnapshot>) -> IqLoss {
        self.recording.lost(self.session(end).unwrap_or_default())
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
        let Some(lost) = self.total(current) else {
            return;
        };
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
    /// The receiver's continuity marker at the last block written, for a
    /// receiver that has one.
    segment: Option<u64>,
    /// How often that marker changed between two written blocks. The
    /// receiver cannot say how many samples are missing at such a place,
    /// or whether any are (#1215).
    possible_gaps: u64,
}

/// The count at which a WAV's possible gaps are logged while it is open.
/// A reader that stays behind gets a marker change with every transfer,
/// some twenty a second, so the later ones are logged once, as the total,
/// when the WAV closes.
const FIRST_POSSIBLE_GAP: u64 = 1;

impl Recording {
    /// Notes the marker of a block that the WAV has received. A gap before
    /// the first block is not in the WAV, so that block only sets the
    /// marker. A receiver without a marker reports nothing here.
    fn mark(&mut self, segment: Option<u64>) {
        let Some(now) = segment else {
            return;
        };
        let before = self.segment.replace(now);
        if before.is_some_and(|before| before != now) {
            self.possible_gaps = self.possible_gaps.saturating_add(1);
            if self.possible_gaps == FIRST_POSSIBLE_GAP {
                tracing::warn!("the receiver's stream may have a gap in the open IQ recording");
            }
        }
    }

    fn lost(&self, end: IqLossSnapshot) -> IqLoss {
        // A gap between two written blocks belongs to this WAV even if both
        // were queued before it opened. A gap before its first sample does not.
        let gaps = self.last.since(self.first.unwrap_or_default());
        // Include a final queue overrun since open. A driver total first
        // reported during a retune has no reliable position in this WAV.
        // A reader can see a block just before the loss count that places
        // it is published.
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
        gaps.plus(tail)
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
        lost: state.iq_loss.recorded(current),
        possible_gaps: state.iq_loss.possible_gaps(),
        write_error,
    };
    if summary.possible_gaps > 0 {
        tracing::warn!(
            possible_gaps = summary.possible_gaps,
            "IQ recording closed with possible gaps"
        );
    }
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

    /// The final count of a receiver whose queue and reader have passed
    /// all the loss that it placed.
    fn ended(live: IqLoss, unplaced_driver: u64) -> IqLossSnapshot {
        IqLossSnapshot {
            live,
            unplaced_driver,
            queued: live,
            read: live,
        }
    }

    #[test]
    fn replaced_receivers_stay_in_the_session_and_their_unplaced_loss_out_of_the_wav() {
        let now = Instant::now();
        let (mut status, tx, rx) = opened(now);
        // Each receiver counts from zero, and the WAV gets a block from each.
        let fresh = Some(IqLossSnapshot::default());
        status.begin(fresh);
        status.written(fresh, None);
        let first = IqLoss {
            driver: 7,
            bridge: 3,
        };
        status.carry(Some(ended(first, 5)), &tx, now);
        status.written(fresh, None);
        // A receiver that counts nothing adds nothing, and keeps the rest.
        status.carry(None, &tx, now);
        let second = IqLoss {
            driver: 2,
            bridge: 1,
        };
        status.carry(Some(ended(second, 4)), &tx, now);
        status.written(fresh, None);
        status.observe(fresh, &tx, true, now);
        // The session: 7 + 5 driver pairs, then 2 + 4 more.
        assert_eq!(reported(&rx), [0, 12, 18]);
        assert_eq!(status.recorded(fresh), first.plus(second));
    }

    /// The queue of the receiver in use overran before the WAV opened, and
    /// again before it closed. No block was written.
    #[test]
    fn a_wav_opened_after_a_replacement_excludes_the_overrun_before_it() {
        let overrun = |bridge| IqLossSnapshot {
            live: IqLoss { driver: 0, bridge },
            ..Default::default()
        };
        let now = Instant::now();
        let (mut status, tx, _rx) = opened(now);
        let earlier = IqLoss {
            driver: 0,
            bridge: 4,
        };
        status.carry(Some(ended(earlier, 0)), &tx, now);
        status.begin(Some(overrun(1)));
        assert_eq!(
            status.recorded(Some(overrun(3))),
            IqLoss {
                driver: 0,
                bridge: 2
            }
        );
    }

    /// The marker of a stream without a gap, and after a possible gap.
    const STEADY: u64 = 7;
    const RESTARTED: u64 = 8;

    /// A status with an open WAV that has received a block at each of
    /// `markers`, from a receiver that counts no loss.
    fn recorded_at(markers: &[Option<u64>]) -> Status {
        let mut status = Status::default();
        status.begin(None);
        for marker in markers {
            status.written(None, *marker);
        }
        status
    }

    #[test]
    fn a_marker_that_changes_between_two_written_blocks_is_a_possible_gap() {
        let steady = [Some(STEADY); 3];
        assert_eq!(recorded_at(&steady).possible_gaps(), 0);
        // The first block has nothing before it to compare with.
        assert_eq!(recorded_at(&[Some(RESTARTED)]).possible_gaps(), 0);
        let one = [Some(STEADY), Some(RESTARTED), Some(RESTARTED)];
        assert_eq!(recorded_at(&one).possible_gaps(), 1);
        // The marker is opaque: a change counts whichever way it goes.
        let two = [Some(STEADY), Some(RESTARTED), Some(STEADY)];
        assert_eq!(recorded_at(&two).possible_gaps(), 2);
    }

    #[test]
    fn a_receiver_without_a_marker_reports_no_possible_gap() {
        assert_eq!(recorded_at(&[None; 3]).possible_gaps(), 0);
    }

    #[test]
    fn the_next_wav_counts_its_possible_gaps_from_its_own_first_block() {
        let mut status = recorded_at(&[Some(STEADY), Some(RESTARTED)]);
        assert_eq!(status.possible_gaps(), 1);
        status.begin(None);
        assert_eq!(status.possible_gaps(), 0);
        // Its first block is not compared with the last WAV's.
        status.written(None, Some(STEADY));
        assert_eq!(status.possible_gaps(), 0);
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
