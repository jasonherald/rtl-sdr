//! Each queued block carries its position in the loss counters. Publish
//! overruns separately too, even if no further send succeeds.
//!
//! Every atomic in this module is read and written with `SeqCst`. The
//! sequence lock in `Counters` depends on the order in which another
//! thread sees its stores, and one ordering throughout is easier to check
//! than a mix. The counters change once for each block that the driver
//! delivers, not for each sample, so a weaker ordering would save nothing
//! that matters. Keep it.

use super::{IqLoss, IqLossSnapshot, PendingBlock};
use libairspy_rs::conversion::Samples;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{SyncSender, TrySendError};

/// Readings that a publish may overlap before the reader gives up its
/// CPU. A publish is at most four stores, so the next reading nearly
/// always succeeds. A reader refused more often than this has met a
/// writer that was descheduled inside a publish, and spinning does not
/// make that writer run.
const SPINS_BEFORE_YIELD: u32 = 16;

/// What a reader does after a reading that a publish overlapped.
#[derive(Debug, PartialEq)]
enum Wait {
    Spin,
    Yield,
}

impl Wait {
    fn after(refusals: u32) -> Self {
        if refusals <= SPINS_BEFORE_YIELD {
            Self::Spin
        } else {
            Self::Yield
        }
    }

    fn run(self) {
        match self {
            Self::Spin => std::hint::spin_loop(),
            Self::Yield => std::thread::yield_now(),
        }
    }
}

/// Add to a total that stops at its largest value instead of wrapping.
/// It is one atomic update, so the total is right with any number of
/// writers, though each total here has one.
fn add(total: &AtomicU64, more: u64) {
    total.update(SeqCst, SeqCst, |now| now.saturating_add(more));
}

#[derive(Default)]
struct Pair {
    driver: AtomicU64,
    bridge: AtomicU64,
}

impl Pair {
    fn load(&self) -> IqLoss {
        IqLoss {
            driver: self.driver.load(SeqCst),
            bridge: self.bridge.load(SeqCst),
        }
    }

    fn store(&self, lost: IqLoss) {
        self.driver.store(lost.driver, SeqCst);
        self.bridge.store(lost.bridge, SeqCst);
    }
}

/// One callback writes while RX runs. After join the owner reconciles the
/// driver total before starting another worker. The sequence keeps each
/// queue boundary consistent with both loss totals.
#[derive(Default)]
pub(super) struct Counters {
    sequence: AtomicU64,
    live: Pair,
    queued: Pair,
    accepted: AtomicBool,
    unplaced_driver: AtomicU64,
    reported: AtomicU64,
}

impl Counters {
    /// Called on the single producer before the settling gate. Count even
    /// deltas intentionally filtered out so join cannot reintroduce them.
    pub fn reported(&self, delta: u64) {
        if delta != 0 {
            add(&self.reported, delta);
        }
    }

    /// The final driver count includes all callback deltas. Only publish
    /// losses for which no callback arrived. Never advance the queue marker.
    pub fn joined(&self, dropped: Option<u64>) {
        let seen = self.reported.swap(0, SeqCst);
        // Require a delivery past the gate. A run stopped while settling
        // has no accepted samples, and failed starts retain the old report.
        if !self.accepted.swap(false, SeqCst) {
            return;
        }
        let missing = dropped.unwrap_or_default().saturating_sub(seen);
        if missing > 0 {
            add(&self.unplaced_driver, missing);
        }
    }

    fn publish(&self, total: IqLoss, queued: bool) {
        self.sequence.fetch_add(1, SeqCst);
        self.live.store(total);
        if queued {
            self.queued.store(total);
        }
        self.sequence.fetch_add(1, SeqCst);
    }

    pub fn snapshot(&self) -> IqLossSnapshot {
        let mut refusals = 0_u32;
        self.snapshot_after(|| {
            refusals = refusals.saturating_add(1);
            Wait::after(refusals).run();
        })
    }

    /// Read both totals until no publish overlapped the reading. `refused`
    /// runs after each reading that one did overlap.
    fn snapshot_after(&self, mut refused: impl FnMut()) -> IqLossSnapshot {
        loop {
            let before = self.sequence.load(SeqCst);
            let total = self.live.load();
            let queued = self.queued.load();
            if before.is_multiple_of(2) && before == self.sequence.load(SeqCst) {
                return IqLossSnapshot {
                    live: total,
                    unplaced_driver: self.unplaced_driver.load(SeqCst),
                    queued,
                    read: IqLoss::default(),
                };
            }
            refused();
        }
    }
}

/// Why the adapter's own callback stops a stream. The driver records only
/// that a callback stopped it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Halt {
    /// The block is not `Float32`. The adapter asks for `Float32Iq` before
    /// every start, so the driver has broken its contract, and what it
    /// delivered must not reach the DSP as samples.
    SampleFormat,
    /// The reader of the queue is gone. The reader is the stream of the
    /// run, so this stops the driver and no stream is left to report it.
    ReaderGone,
}

/// Only account for accepted RX time, excluding the deliberate settling
/// window. The callback never waits on the reader or logs on the hot path.
/// An error stops the stream.
pub(super) fn bridge_transfer(
    tx: &SyncSender<PendingBlock>,
    samples: &Samples<'_>,
    driver: u64,
    counts: &Counters,
) -> Result<(), Halt> {
    let Samples::Float32(block) = samples else {
        return Err(Halt::SampleFormat);
    };
    let mut lost = counts.live.load();
    lost.driver = lost.driver.saturating_add(driver);
    let pending = PendingBlock {
        samples: block.to_vec(),
        consumed: 0,
        lost,
    };
    match tx.try_send(pending) {
        Ok(()) => counts.publish(lost, true),
        Err(TrySendError::Full(data)) => {
            lost.bridge = lost.bridge.saturating_add((data.samples.len() / 2) as u64);
            counts.publish(lost, false);
        }
        Err(TrySendError::Disconnected(_)) => return Err(Halt::ReaderGone),
    }
    counts.accepted.store(true, SeqCst);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The callback publishes the live total and the queued total one
    /// after the other. A reading that finds a publish half done is
    /// refused, and the snapshot is the pair of the finished publish.
    #[test]
    fn airspy_snapshot_waits_for_a_publish_in_progress() {
        let earlier = IqLoss {
            driver: 1,
            bridge: 2,
        };
        let later = IqLoss {
            driver: 5,
            bridge: 7,
        };
        let counts = Counters::default();
        counts.publish(earlier, true);
        // The callback has begun its next publish, and has stored the live
        // total only.
        counts.sequence.fetch_add(1, SeqCst);
        counts.live.store(later);
        let mut refused = 0;
        let snapshot = counts.snapshot_after(|| {
            refused += 1;
            assert_eq!(refused, 1, "a finished publish was refused");
            // The callback finishes while the reader waits.
            counts.queued.store(later);
            counts.sequence.fetch_add(1, SeqCst);
        });
        assert_eq!(refused, 1, "a publish that was half done was read");
        assert_eq!((snapshot.live, snapshot.queued), (later, later));
    }

    /// A publish is at most four stores, so a reader that meets one reads
    /// again at once. A reader that is still refused after
    /// `SPINS_BEFORE_YIELD` readings gives up its CPU, because the writer
    /// is not running.
    #[test]
    fn a_refused_reader_spins_first_and_then_yields() {
        assert_eq!(Wait::after(1), Wait::Spin);
        assert_eq!(Wait::after(SPINS_BEFORE_YIELD), Wait::Spin);
        assert_eq!(Wait::after(SPINS_BEFORE_YIELD + 1), Wait::Yield);
        assert_eq!(Wait::after(u32::MAX), Wait::Yield);
    }

    /// `fetch_add` would wrap. A loss total stays at its largest value.
    #[test]
    fn a_loss_total_stops_at_its_largest_value() {
        const NEARLY_FULL: u64 = u64::MAX - 1;
        const MORE: u64 = 5;
        let total = AtomicU64::new(NEARLY_FULL);
        add(&total, MORE);
        assert_eq!(total.load(SeqCst), u64::MAX);
        let counts = Counters::default();
        counts.reported(NEARLY_FULL);
        counts.reported(MORE);
        assert_eq!(counts.reported.load(SeqCst), u64::MAX);
    }

    /// A run counts at the join once a block has passed the gate, also
    /// when the queue had no room for any of its blocks. What the driver
    /// lost after its last callback is then still added.
    #[test]
    fn airspy_run_whose_blocks_all_found_the_queue_full_still_counts_at_the_join() {
        const PAIRS: usize = 4;
        const LOST_BEFORE_THE_BLOCK: u64 = 3;
        const LOST_AFTER_IT: u64 = 7;
        // A queue with no room: the bridge loses every block.
        let (tx, _rx) = std::sync::mpsc::sync_channel(0);
        let counts = Counters::default();
        counts.reported(LOST_BEFORE_THE_BLOCK);
        assert_eq!(
            bridge_transfer(
                &tx,
                &Samples::Float32(&[0.0; PAIRS * 2]),
                LOST_BEFORE_THE_BLOCK,
                &counts
            ),
            Ok(())
        );
        counts.joined(Some(LOST_BEFORE_THE_BLOCK + LOST_AFTER_IT));
        let totals = counts.snapshot();
        assert_eq!(
            totals.live,
            IqLoss {
                driver: LOST_BEFORE_THE_BLOCK,
                bridge: PAIRS as u64
            }
        );
        assert_eq!(totals.unplaced_driver, LOST_AFTER_IT);
    }

    #[test]
    fn airspy_variable_blocks_include_final_overrun_without_a_later_callback() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let counts = Counters::default();
        let send = |pairs: usize, driver| {
            assert_eq!(
                bridge_transfer(
                    &tx,
                    &Samples::Float32(&vec![0.0; pairs * 2]),
                    driver,
                    &counts
                ),
                Ok(())
            );
        };
        send(2, 123);
        send(2, 0);
        send(5, 9);
        assert_eq!(
            counts.snapshot().total(),
            IqLoss {
                driver: 132,
                bridge: 7
            }
        );
        let first = rx.try_recv().expect("queued block");
        assert_eq!(
            first.lost,
            IqLoss {
                driver: 123,
                bridge: 0
            }
        );
        assert_eq!(counts.snapshot().queued, first.lost);
        send(3, 0);
        let baseline = counts.snapshot().total();
        send(11, 1);
        drop(tx);
        assert_eq!(rx.try_recv().expect("queued block").lost, baseline);
        assert_eq!(counts.snapshot().queued, baseline);
        assert_eq!(
            counts.snapshot().total().since(baseline),
            IqLoss {
                driver: 1,
                bridge: 11
            }
        );
    }
}
