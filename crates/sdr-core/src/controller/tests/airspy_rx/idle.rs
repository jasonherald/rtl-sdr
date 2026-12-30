use super::*;
use std::time::Instant;

const IDLE_READS: usize = 5;

/// Read an idle receiver `IDLE_READS` times, then stop. Returns how often
/// its loss totals were taken before the stop, and for the stop.
fn snapshots_on_idle_reads(clock: fn() -> Instant) -> (usize, usize) {
    let (tx_snapshot, snapshots) = mpsc::channel();
    let receiver = Receiver {
        snapshots: Some(tx_snapshot),
        ..Default::default()
    };
    let (mut state, tx, _rx) = setup_with_clock(receiver, clock);
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    for _ in 0..IDLE_READS {
        process_iq_block(&mut state, &tx, &fft);
    }
    let while_idle = snapshots.try_iter().count();
    handle_command(&mut state, &tx, UiToDsp::Stop);
    (while_idle, snapshots.try_iter().count())
}

#[test]
fn loss_snapshot_is_not_taken_on_idle_reads() {
    assert_eq!(snapshots_on_idle_reads(stopped_clock), (0, 1));
}

/// The totals of an idle receiver are taken when the controller's clock
/// says that the interval has passed, however long the reads took.
#[test]
fn loss_snapshot_is_taken_on_an_idle_read_once_the_interval_has_passed() {
    assert_eq!(snapshots_on_idle_reads(striding_clock), (IDLE_READS, 1));
}

/// For the cadence check, wait for the first periodic snapshot. For
/// the latency check, send Stop as soon as the receiver starts waiting.
fn idle_session(wait_for_tick: bool) -> (usize, Duration) {
    let (tx_snapshot, snapshots) = mpsc::channel();
    let (reads, started) = mpsc::channel();
    let receiver = Receiver {
        reads: Some(reads),
        snapshots: Some(tx_snapshot),
        ..Default::default()
    };
    let (mut state, tx, events) = setup(receiver);
    let (commands, queue) = mpsc::channel();
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    let ui = std::thread::spawn(move || {
        let budget = started.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(budget, SOURCE_READ_WAIT);
        if wait_for_tick {
            snapshots
                .recv_timeout(Duration::from_secs(3))
                .expect("periodic snapshot");
        }
        let sent = Instant::now();
        commands.send(UiToDsp::Stop).unwrap();
        while !matches!(
            events.recv_timeout(Duration::from_secs(2)).unwrap(),
            DspToUi::SourceStopped(_)
        ) {}
        let latency = sent.elapsed();
        assert_eq!(snapshots.try_iter().count(), 1, "final flush on Stop");
        (1 + started.try_iter().count(), latency)
    });
    run_controller(&mut state, &tx, &queue, &fft);
    let (reads, latency) = ui.join().unwrap();
    assert!(!state.running && state.source.is_none());
    (reads, latency)
}

/// Only too many reads means polling. A loaded machine completes fewer
/// reads before the first periodic snapshot, and that is not a failure.
#[test]
fn controller_does_not_poll_while_idle() {
    /// Reads beyond one per wait that a slow hand-over to the test's
    /// second thread may add.
    const SLACK_READS: u128 = 10;
    let (reads, _) = idle_session(true);
    let one_per_wait = iq_loss::IDLE_SAMPLE_INTERVAL.as_millis() / SOURCE_READ_WAIT.as_millis();
    assert!(reads as u128 <= one_per_wait + SLACK_READS, "{reads}");
}

#[test]
fn command_latency_is_bounded_while_source_is_idle() {
    let (_, latency) = idle_session(false);
    assert!(
        latency < SOURCE_READ_WAIT + Duration::from_millis(150),
        "{latency:?}"
    );
}
