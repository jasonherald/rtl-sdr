use super::*;
use std::time::Instant;

#[test]
fn loss_snapshot_is_not_taken_on_idle_reads() {
    let (tx_snapshot, snapshots) = mpsc::channel();
    let receiver = Receiver {
        snapshots: Some(tx_snapshot),
        ..Default::default()
    };
    let (mut state, tx, _rx) = setup(receiver);
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    for _ in 0..5 {
        process_iq_block(&mut state, &tx, &fft);
    }
    assert_eq!(snapshots.try_iter().count(), 0);
    handle_command(&mut state, &tx, UiToDsp::Stop);
    assert_eq!(snapshots.try_iter().count(), 1);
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

#[test]
fn controller_does_not_poll_while_idle() {
    let (reads, _) = idle_session(true);
    let expected = Duration::from_secs(1).as_millis() / SOURCE_READ_WAIT.as_millis();
    assert!(
        (expected / 2..=expected + 10).contains(&(reads as u128)),
        "{reads}"
    );
}

#[test]
fn command_latency_is_bounded_while_source_is_idle() {
    let (_, latency) = idle_session(false);
    assert!(
        latency < SOURCE_READ_WAIT + Duration::from_millis(150),
        "{latency:?}"
    );
}
