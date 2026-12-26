//! Loss accounting lives outside the queue. A full last send has no
//! following block on which to piggyback a warning.

use libairspy_rs::conversion::Samples;
use sdr_pipeline::source_manager::IqLoss;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{SyncSender, TrySendError};

/// A single driver callback writes these counters. Stream changes join
/// that worker before starting a new one. The sequence keeps both halves
/// of a mixed loss on the same side of a recording boundary.
#[derive(Default)]
pub(super) struct Counters {
    sequence: AtomicU64,
    driver: AtomicU64,
    bridge: AtomicU64,
}

impl Counters {
    fn add(&self, driver: u64, bridge: u64) {
        if driver == 0 && bridge == 0 {
            return;
        }
        self.sequence.fetch_add(1, SeqCst);
        self.driver
            .store(self.driver.load(SeqCst).saturating_add(driver), SeqCst);
        self.bridge
            .store(self.bridge.load(SeqCst).saturating_add(bridge), SeqCst);
        self.sequence.fetch_add(1, SeqCst);
    }

    pub fn snapshot(&self) -> IqLoss {
        loop {
            let before = self.sequence.load(SeqCst);
            let loss = IqLoss {
                driver: self.driver.load(SeqCst),
                bridge: self.bridge.load(SeqCst),
            };
            if before.is_multiple_of(2) && before == self.sequence.load(SeqCst) {
                return loss;
            }
            std::hint::spin_loop();
        }
    }
}

/// Only account for accepted RX time, excluding the deliberate settling
/// window. The callback never waits on the reader or logs on the hot path.
pub(super) fn bridge_transfer(
    tx: &SyncSender<Vec<f32>>,
    samples: &Samples<'_>,
    driver: u64,
    counts: &Counters,
) -> bool {
    let Samples::Float32(block) = samples else {
        return false;
    };
    let missed = match tx.try_send(block.to_vec()) {
        Ok(()) => 0,
        Err(TrySendError::Full(data)) => (data.len() / 2) as u64,
        Err(TrySendError::Disconnected(_)) => return false,
    };
    counts.add(driver, missed);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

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
            counts.snapshot(),
            IqLoss {
                driver: 132,
                bridge: 7
            }
        );
        assert!(rx.try_recv().is_ok());
        send(3, 0);
        let baseline = counts.snapshot();
        send(11, 1);
        drop(tx);
        assert_eq!(
            counts.snapshot().since(baseline),
            IqLoss {
                driver: 1,
                bridge: 11
            }
        );
    }
}
