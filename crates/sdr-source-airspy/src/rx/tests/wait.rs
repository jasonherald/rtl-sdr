//! How a waiting read ends, at the stream. A whole source waits on the
//! driver's simulated radio in `tests/simulated/ending.rs`.
use super::*;
use std::time::Instant;

/// How long a read waits before the test signals it.
const SIGNAL_AFTER: Duration = Duration::from_millis(30);
/// Allow for CI scheduling.
const TOLERANCE: Duration = Duration::from_millis(250);

fn idle() -> (Mock, Stream) {
    let mut receiver = Mock::default();
    let mut stream = Stream::start(&mut receiver, 2_500_000).expect("start");
    stream.resume(false);
    settle(&mut receiver, &mut stream, false);
    (receiver, stream)
}

#[test]
fn short_block_arriving_during_a_wait_is_returned_without_waiting_for_more() {
    let (mut receiver, mut stream) = idle();
    let mut callback = receiver.callbacks.pop().expect("callback");
    let start = Instant::now();
    let read = std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(SIGNAL_AFTER);
            assert!(callback(&Samples::Float32(&[0.25, -0.25]), 0));
        });
        // One pair arrives for eight places: a read must not wait to fill them.
        stream.read_run(
            &receiver,
            &mut [Complex::default(); 8],
            Duration::from_secs(2),
        )
    });
    assert_eq!(read.expect("delivery"), 1);
    assert!(start.elapsed() < SIGNAL_AFTER + TOLERANCE);
}

#[test]
fn reader_failure_is_seen_within_one_wait() {
    let (mut receiver, mut stream) = idle();
    // The consumer still owns its sender. Only the driver's streaming
    // flag can reveal the failed USB reader at the timeout.
    receiver.ending = Ending::of(RxStopReason::Transfer(TransferError::Stall));
    receiver.end_run();
    let wait = Duration::from_millis(60);
    let start = Instant::now();
    let result = stream.read_run(&receiver, &mut [Complex::default()], wait);
    assert!(matches!(result, Err(SourceError::ReadFailed(why)) if why.contains("stalled")));
    assert!(start.elapsed() < wait + TOLERANCE);
}
