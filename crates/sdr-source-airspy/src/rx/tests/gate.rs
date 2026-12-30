//! The gate between the driver's callback and the reader's queue, with
//! the callback on a thread of its own, as the driver runs it.
use super::*;
use crate::IqLoss;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};

/// A liveness bound. Nothing waits this long unless it is broken.
const WAIT: Duration = Duration::from_secs(30);
/// How long the test holds the gate for a callback that waits for it. A
/// callback that does not wait has returned long before, and the test goes
/// on at once: the time passes only when the test fails.
const PROMPT: Duration = Duration::from_secs(10);

/// The reader holds the gate while it pauses or resumes. The callback is
/// on the driver's thread and never waits for it: it gives up that block
/// and keeps the stream.
#[test]
fn callback_gives_up_a_block_instead_of_waiting_for_a_held_gate() {
    let (mut receiver, stream) = idle();
    let mut callback = receiver.callbacks.pop().expect("callback");
    let (done, returned) = mpsc::channel();
    let kept = std::thread::scope(|scope| {
        let held = stream
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        scope.spawn(move || {
            let _ = done.send(callback(&Samples::Float32(&[0.5; 4]), 0));
        });
        // The gate is released only after the callback has answered, or
        // has failed to.
        let kept = returned.recv_timeout(PROMPT);
        drop(held);
        kept
    });
    assert_eq!(kept, Ok(true), "waited for the gate, or ended the stream");
    assert!(stream.blocks.try_recv().is_err(), "the block was given up");
}

/// Rounds of pause, resume, read and snapshot.
const ROUNDS: u16 = 100;
/// Reads in each round after the first one, each followed by a snapshot.
/// A read makes room in the queue. The callback fills it at once, so its
/// publish and the snapshot overlap.
const READS_PER_ROUND: usize = 1_024;
/// Far smaller than the driver's blocks, so that the callback publishes
/// far more often. A snapshot that does not look at the sequence again
/// after its reads failed this test in 100 of 100 runs with this size, and
/// in 23 of 100 with blocks of 4,096 pairs.
const BLOCK_PAIRS: usize = 4;
/// Pairs that the driver reports lost before each block.
const LOST_BEFORE_EACH_BLOCK: u64 = 3;
/// Pairs that the driver lost after the last block. Only its final total
/// has them.
const LOST_AFTER_THE_LAST_BLOCK: u64 = 5;

/// Ends the callback's loop when the reader's side is done, also when an
/// assertion there fails. The scope would wait for the thread for ever.
struct Finish<'a>(&'a AtomicBool);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Neither total of `earlier` is ahead of the same total of `later`.
fn not_ahead(earlier: IqLoss, later: IqLoss) -> bool {
    earlier.driver <= later.driver && earlier.bridge <= later.bridge
}

/// The pairs of one read all carry this round's number, at the scale of
/// the samples that the adapter hands on.
fn all_from(round: u16, pairs: &[Complex]) -> bool {
    // The value itself, bit for bit: small whole numbers are exact.
    let tag = (f32::from(round) * crate::FLOAT32_FULLSCALE_SCALE).to_bits();
    pairs
        .iter()
        .all(|pair| pair.re.to_bits() == tag && pair.im.to_bits() == tag)
}

/// The callback's thread: one block after the other, each with the number
/// of the round it was made in, until the reader is done. Returns what the
/// blocks reported lost.
fn produce(
    mut callback: impl FnMut(&Samples<'_>, u64) -> bool,
    round: &AtomicU16,
    done: &AtomicBool,
) -> u64 {
    let mut reported = 0;
    let mut tag = 0;
    let mut block = vec![f32::from(tag); BLOCK_PAIRS * 2];
    while !done.load(Ordering::Acquire) {
        let now = round.load(Ordering::Acquire);
        if now != tag {
            tag = now;
            block.fill(f32::from(tag));
        }
        let kept = callback(&Samples::Float32(&block), LOST_BEFORE_EACH_BLOCK);
        assert!(kept, "the callback ended the stream");
        reported += LOST_BEFORE_EACH_BLOCK;
    }
    reported
}

/// What the reader has seen so far. Neither total goes back.
struct Seen {
    /// The live total of the newest snapshot.
    live: IqLoss,
    /// The reader's marker.
    marker: IqLoss,
}

/// One read, then a snapshot while the callback fills the room that the
/// read made.
fn read_then_snapshot(stream: &mut Stream, now: u16, out: &mut [Complex], seen: &mut Seen) {
    let count = stream.read(out, Duration::ZERO).expect("live");
    assert!(all_from(now, &out[..count]), "round {now}");
    // The reader's marker can be ahead of a snapshot for a moment: a block
    // is queued before its loss is published. It never goes back.
    assert!(not_ahead(seen.marker, stream.read_loss), "round {now}");
    seen.marker = stream.read_loss;
    let totals = stream.losses.snapshot();
    assert!(not_ahead(totals.queued, totals.live), "{totals:?}");
    assert!(not_ahead(seen.live, totals.live), "{totals:?}");
    seen.live = totals.live;
}

/// The callback runs at full speed on its own thread while the reader
/// pauses, resumes, reads and takes snapshots. No step waits for a time:
/// the test ends after a fixed number of rounds.
#[test]
fn gate_queue_and_loss_totals_hold_while_the_callback_runs_at_full_speed() {
    let (mut receiver, mut stream) = idle();
    let callback = receiver.callbacks.pop().expect("callback");
    let round = AtomicU16::new(0);
    let done = AtomicBool::new(false);
    let reported = std::thread::scope(|scope| {
        let producer = scope.spawn(|| produce(callback, &round, &done));
        let finish = Finish(&done);
        let mut out = vec![Complex::default(); BLOCK_PAIRS];
        let mut seen = Seen {
            live: IqLoss::default(),
            marker: stream.read_loss,
        };
        for now in 1..=ROUNDS {
            stream.pause();
            // Every block that the callback makes from here on carries
            // this round's number. At most one older block is on its way,
            // and settling drops the first block after a resume.
            round.store(now, Ordering::Release);
            let paused = stream.read(&mut out, Duration::ZERO);
            assert_eq!(paused, Some(0), "a paused stream delivered samples");
            stream.resume(false);
            let first = stream.read_run(&receiver, &mut out, WAIT).expect("live");
            assert!(first > 0, "no block came through the gate");
            assert!(all_from(now, &out[..first]), "round {now}");
            for _ in 0..READS_PER_ROUND {
                read_then_snapshot(&mut stream, now, &mut out, &mut seen);
            }
        }
        drop(finish);
        producer.join().expect("producer")
    });

    // Every loss that a block reported was counted as it came, so the join
    // adds only what the driver lost after the last block.
    receiver.ending.dropped = Some(reported + LOST_AFTER_THE_LAST_BLOCK);
    let (cause, cleanup) = crate::diagnostics::join(&mut receiver, Some(&stream.losses), None);
    assert_eq!((cause, cleanup), (None, Ok(())));
    let totals = stream.losses.snapshot();
    assert_eq!(totals.unplaced_driver, LOST_AFTER_THE_LAST_BLOCK);
    assert!(totals.live.driver <= reported, "{totals:?}");
}
