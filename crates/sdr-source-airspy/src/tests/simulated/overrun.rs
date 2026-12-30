//! The driver counts the blocks it had no room for, and reports the count
//! with the next block that it takes.
use super::*;
use crate::bias::BiasDevice;
use crate::rx::Receiver;
use std::sync::mpsc;

/// More than the driver can hold while the callback keeps one block.
const FLOOD_BLOCKS: usize = 64;

#[test]
fn driver_overrun_is_reported_with_the_next_block() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut device = radio.open();
    let (holding, held) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let (report, reports) = mpsc::channel();
    let mut first = true;
    device.run(move |_, lost| {
        if std::mem::take(&mut first) {
            // Keep the driver's consumer busy until the radio has overrun it.
            holding.send(()).ok();
            released.recv().ok();
        }
        report.send(lost).is_ok()
    })?;
    radio.queue_blocks(1);
    held.recv_timeout(WAIT).expect("the first block");
    radio.flood_blocks(FLOOD_BLOCKS);
    let deadline = Instant::now() + WAIT;
    while radio.queued_blocks() > 0 {
        assert!(Instant::now() < deadline, "the radio kept its blocks");
        std::thread::sleep(POLL);
    }
    release.send(()).expect("the callback is waiting");
    // The count travels with the first block that the driver takes after
    // the loss. The blocks it held during the flood report none. This one
    // cannot be lost to a queue that is still draining: the radio holds a
    // block from `queue_blocks` back until the driver has room for it.
    radio.queue_blocks(1);
    let lost = std::iter::from_fn(|| reports.recv_timeout(WAIT).ok()).find(|&lost| lost > 0);
    assert!(lost.is_some(), "no block reported the overrun");
    device.stop().map_err(SourceError::ReadFailed)
}
