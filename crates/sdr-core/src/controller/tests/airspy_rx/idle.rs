use super::*;
use std::time::Instant;

#[test]
fn loss_snapshot_is_not_taken_on_idle_reads() {
    let receiver = Receiver::default();
    let snapshots = receiver.snapshots.clone();
    let (mut state, tx, _rx) = setup(receiver);
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    for _ in 0..5 {
        process_iq_block(&mut state, &tx, &fft);
    }
    assert_eq!(snapshots.load(Ordering::Relaxed), 0);
    handle_command(&mut state, &tx, UiToDsp::Stop);
    assert_eq!(snapshots.load(Ordering::Relaxed), 1);
}

/// Run the real controller until the UI sends Stop during a wait. The
/// first read starts the clock, excluding controller setup and teardown.
fn idle_session(duration: Duration) -> (usize, Duration, usize) {
    let (reads, started) = mpsc::channel();
    let receiver = Receiver {
        reads: Some(reads),
        ..Default::default()
    };
    let snapshots = receiver.snapshots.clone();
    let (mut state, tx, events) = setup(receiver);
    let (commands, queue) = mpsc::channel();
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    let ui = std::thread::spawn(move || {
        let budget = started.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(budget, SOURCE_READ_WAIT);
        std::thread::sleep(duration);
        let sent = Instant::now();
        commands.send(UiToDsp::Stop).unwrap();
        while !matches!(
            events.recv_timeout(Duration::from_secs(2)).unwrap(),
            DspToUi::SourceStopped(_)
        ) {}
        (1 + started.try_iter().count(), sent.elapsed())
    });
    run_controller(&mut state, &tx, &queue, &fft);
    let (reads, latency) = ui.join().unwrap();
    assert!(!state.running && state.source.is_none());
    (reads, latency, snapshots.load(Ordering::Relaxed))
}

#[test]
fn controller_does_not_poll_while_idle() {
    let (reads, _, snapshots) = idle_session(Duration::from_secs(1));
    let expected = Duration::from_secs(1).as_millis() / SOURCE_READ_WAIT.as_millis();
    assert!(
        (expected / 2..=expected + 10).contains(&(reads as u128)),
        "{reads}"
    );
    // One periodic observation plus the final flush on Stop.
    assert_eq!(snapshots, 2);
}

#[test]
fn command_latency_is_bounded_while_source_is_idle() {
    let (reads, latency, _) = idle_session(Duration::ZERO);
    assert!(reads <= 2, "{reads} reads");
    assert!(
        latency < SOURCE_READ_WAIT + Duration::from_millis(150),
        "{latency:?}"
    );
}
