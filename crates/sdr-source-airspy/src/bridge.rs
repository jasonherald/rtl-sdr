//! Each queued block carries its position in the loss counters. Publish
//! overruns separately too, even if no further send succeeds.

use super::{IqLoss, IqLossSnapshot, PendingBlock};
use libairspy_rs::conversion::Samples;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{SyncSender, TrySendError};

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
            self.reported
                .store(self.reported.load(SeqCst).saturating_add(delta), SeqCst);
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
            let previous = self.unplaced_driver.load(SeqCst);
            self.unplaced_driver
                .store(previous.saturating_add(missing), SeqCst);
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

    /// Wait for the callback to finish a publish, never for the reader.
    pub fn snapshot(&self) -> IqLossSnapshot {
        loop {
            if let Some(snapshot) = self.try_snapshot() {
                return snapshot;
            }
            std::hint::spin_loop();
        }
    }

    /// One reading of both totals. `None` if the callback was between the
    /// two halves of a publish, or published while this read them.
    fn try_snapshot(&self) -> Option<IqLossSnapshot> {
        let before = self.sequence.load(SeqCst);
        let total = self.live.load();
        let queued = self.queued.load();
        let stable = before.is_multiple_of(2) && before == self.sequence.load(SeqCst);
        stable.then(|| IqLossSnapshot {
            live: total,
            unplaced_driver: self.unplaced_driver.load(SeqCst),
            queued,
            read: IqLoss::default(),
        })
    }
}

/// Only account for accepted RX time, excluding the deliberate settling
/// window. The callback never waits on the reader or logs on the hot path.
pub(super) fn bridge_transfer(
    tx: &SyncSender<PendingBlock>,
    samples: &Samples<'_>,
    driver: u64,
    counts: &Counters,
) -> bool {
    let Samples::Float32(block) = samples else {
        return false;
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
        Err(TrySendError::Disconnected(_)) => return false,
    }
    counts.accepted.store(true, SeqCst);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The callback publishes the live total and the queued total one
    /// after the other. No snapshot is taken from a publish that is half
    /// done: `snapshot` returns the pair of the finished one.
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
        assert_eq!(counts.try_snapshot(), None, "a pair from two publishes");
        let (ready, reader_is_ready) = std::sync::mpsc::channel();
        let shared = &counts;
        let snapshot = std::thread::scope(|scope| {
            scope.spawn(move || {
                // The callback goes on once the reader has been refused.
                let _ = reader_is_ready.recv();
                shared.queued.store(later);
                shared.sequence.fetch_add(1, SeqCst);
            });
            let _ = ready.send(());
            shared.snapshot()
        });
        assert_eq!((snapshot.live, snapshot.queued), (later, later));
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
        assert!(bridge_transfer(
            &tx,
            &Samples::Float32(&[0.0; PAIRS * 2]),
            LOST_BEFORE_THE_BLOCK,
            &counts
        ));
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
            assert!(bridge_transfer(
                &tx,
                &Samples::Float32(&vec![0.0; pairs * 2]),
                driver,
                &counts
            ));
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
