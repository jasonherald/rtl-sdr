//! The shutdown total is per driver run, while the UI follows a Play session.
use super::*;

const TUNED: Setting = Setting::Frequency(100_000_000);
const RETUNED: Setting = Setting::Frequency(107_000_000);

/// The owner's stop of a run for which the driver counted this loss.
fn finished(total: u64) -> Ending {
    Ending {
        dropped: Some(total),
        ..Ending::default()
    }
}

#[test]
fn airspy_final_driver_total_includes_callback_deltas_and_never_reduces_loss() {
    for (final_total, expected) in [(None, 13), (Some(0), 13), (Some(13), 13), (Some(30), 30)] {
        let (mut receiver, mut source) = live_adapter();
        assert!(receiver.callbacks[0](&Samples::Float32(&[0.5; 4]), 13));
        if let Some(total) = final_total {
            receiver.ending = finished(total);
        }
        assert_eq!(source.iq_loss().expect("live").total().driver, 13);
        stop(&mut source, receiver).expect("stop");
        source.stop().expect("repeat stop");
        let end = source.iq_loss().expect("final");
        assert_eq!(end.total().driver, expected);
        assert_eq!(end.queued.driver, 13);
        assert_eq!(end.total().bridge, 0);
    }
}

#[test]
fn airspy_terminal_overrun_survives_disconnect_and_failed_receiver_off() {
    let (mut receiver, mut source) = live_adapter();
    // The reader's own OFF request fails, and so does the owner's.
    receiver.ending = Ending {
        reason: RxStopReason::Transfer(TransferError::Disconnected),
        off_failures: 2,
        ..finished(65_536)
    };
    let err = stop(&mut source, receiver)
        .expect_err("RX and cleanup failed")
        .to_string();
    assert!(err.contains("disconnected") && !err.contains("OFF unconfirmed"));
    let end = source.iq_loss().expect("loss report");
    assert_eq!(end.total().driver, 65_536);
    assert_eq!(end.queued.driver, 0);
}

#[test]
fn airspy_failed_restart_never_reuses_the_previous_runs_total() {
    for rollback_fails in [false, true] {
        let (mut receiver, mut source) = live_adapter();
        receiver.ending = finished(19);
        receiver.fail_start.extend([true, rollback_fails]);
        Stream::change(
            &mut source.stream,
            &mut receiver,
            asked(TUNED),
            asked(RETUNED),
        )
        .expect_err("restart failed");
        assert_eq!(source.iq_loss().expect("paused").total().driver, 19);
        if !rollback_fails {
            let restored = source.stream.as_mut().expect("restored stream");
            settle(&mut receiver, restored, false);
            deliver(&mut receiver, 2, 0.25);
            receiver.ending = finished(11);
        }
        stop(&mut source, receiver).expect("close");
        assert_eq!(
            source.iq_loss().expect("final").total().driver,
            if rollback_fails { 19 } else { 30 }
        );
    }
}

#[test]
fn airspy_driver_final_and_bridge_overrun_survive_rate_change_separately() {
    let (mut receiver, mut source) = live_adapter();
    for _ in 1..BLOCK_CHANNEL_BOUND {
        deliver(&mut receiver, 1, 0.25);
    }
    assert!(receiver.callbacks[0](&Samples::Float32(&[0.5; 6]), 8));
    receiver.ending = finished(25);
    let (old_rate, new_rate) = TARGETS[2];
    Stream::change(
        &mut source.stream,
        &mut receiver,
        asked(old_rate),
        asked(new_rate),
    )
    .expect("new rate");
    let snapshot = source.iq_loss().expect("previous run");
    assert_eq!(snapshot.total().driver, 25);
    // Three pairs on the full queue and one racing the stop.
    assert_eq!(snapshot.total().bridge, 4);
    assert_eq!(snapshot.queued.driver, 0);
    settle(
        &mut receiver,
        source.stream.as_mut().expect("new run"),
        false,
    );
    assert!(receiver.callbacks[1](&Samples::Float32(&[0.5; 4]), 6));
    receiver.ending = finished(7);
    assert_eq!(
        read_now(&mut source, &receiver, &mut [Complex::default()]).expect("read"),
        1
    );
    let current = source.iq_loss().expect("read loss");
    assert_eq!(current.read.driver, 14);
    assert_eq!(current.total().driver, 31);
    assert_eq!(current.unplaced_driver, 17);
    stop(&mut source, receiver).expect("stop");
    let end = source.iq_loss().expect("both runs");
    assert_eq!(end.total().driver, 32);
    assert_eq!(end.total().bridge, 4);
}

#[test]
fn airspy_settling_reports_are_not_reintroduced_at_join() {
    let mut receiver = Mock::default();
    let mut stream = Stream::start(&mut receiver, 2_500_000).expect("start");
    assert!(receiver.callbacks[0](&Samples::Float32(&[0.0; 2]), 8));
    stream.resume(false);
    assert!(receiver.callbacks[0](&Samples::Float32(&[0.0; 2]), 11));
    deliver(&mut receiver, 25_000, 0.0);
    assert!(receiver.callbacks[0](&Samples::Float32(&[0.5; 2]), 3));
    assert!(read(&mut stream).is_some());
    assert_eq!(stream.losses.snapshot().total().driver, 3);
    receiver.ending = finished(8 + 11 + 3 + 5);
    crate::diagnostics::pause(&mut receiver, &stream.losses, None).expect("join");
    assert_eq!(stream.losses.snapshot().total().driver, 3 + 5);
}

#[test]
fn airspy_stop_during_settling_excludes_terminal_overruns() {
    let (mut receiver, mut source) = live_adapter();
    receiver.ending = finished(23);
    Stream::change(
        &mut source.stream,
        &mut receiver,
        asked(TUNED),
        asked(RETUNED),
    )
    .expect("retune");
    // The board buffer and this first short settling transfer are discarded.
    deliver(&mut receiver, 1, 0.0);
    deliver(&mut receiver, 64, 0.0);
    receiver.ending = finished(65_536);
    stop(&mut source, receiver).expect("stop before any accepted delivery");
    let end = source.iq_loss().expect("session");
    assert_eq!(end.total().driver, 23);
    assert_eq!(end.live.driver, 0);
}

/// One delivered block that reports `driver` pairs lost before it.
fn report_loss(receiver: &mut Mock, driver: u64) {
    let callback = receiver.callbacks.last_mut().expect("started");
    assert!(callback(&Samples::Float32(&[0.5; 4]), driver));
}

fn read_everything_queued(source: &mut AirspySource, receiver: &Mock) {
    let mut out = vec![Complex::default(); 65_536];
    while read_now(source, receiver, &mut out).expect("read") != 0 {}
}

/// The first block of a settled run, read by the app.
fn read_first_block(source: &mut AirspySource, receiver: &mut Mock, driver: u64) {
    settle(receiver, source.stream.as_mut().expect("new run"), false);
    report_loss(receiver, driver);
    let read = read_now(source, receiver, &mut [Complex::default()]).expect("read");
    assert_eq!(read, 1);
}

/// Loses pairs somewhere along the stream of a running adapter.
type Lose = fn(&mut AirspySource, &mut Mock);

// A scan takes `read` right after its retune and requires every later read
// to show the same value (#1184).
#[test]
fn airspy_retune_starts_the_read_marker_at_the_loss_already_counted() {
    let earlier: [(&str, Lose); 4] = [
        ("read before the retune", |source, receiver| {
            report_loss(receiver, 13);
            read_everything_queued(source, receiver);
        }),
        ("still queued at the retune", |_, receiver| {
            report_loss(receiver, 13);
        }),
        ("dropped at a full queue", |_, receiver| {
            for _ in 1..BLOCK_CHANNEL_BOUND {
                deliver(receiver, 1, 0.25);
            }
            deliver(receiver, 3, 0.5);
        }),
        // No block carries a total the driver reports only at the join.
        ("partly reported when the old run ended", |_, receiver| {
            report_loss(receiver, 13);
            receiver.ending = finished(13 + 19);
        }),
    ];
    for (case, lose) in earlier {
        let (mut receiver, mut source) = live_adapter();
        lose(&mut source, &mut receiver);
        Stream::change(
            &mut source.stream,
            &mut receiver,
            asked(TUNED),
            asked(RETUNED),
        )
        .expect("retune");
        let restarted = source.iq_loss().expect("new run");
        assert_ne!(restarted.live, crate::IqLoss::default(), "{case}");
        assert_eq!(restarted.read, restarted.live, "{case}");
        read_first_block(&mut source, &mut receiver, 0);
        let first = source.iq_loss().expect("first read");
        assert_eq!(first.read, restarted.read, "{case}");
    }
}

#[test]
fn airspy_loss_with_the_first_block_of_a_run_moves_the_read_marker_by_that_loss() {
    let (mut receiver, mut source) = live_adapter();
    report_loss(&mut receiver, 13);
    Stream::change(
        &mut source.stream,
        &mut receiver,
        asked(TUNED),
        asked(RETUNED),
    )
    .expect("retune");
    let restarted = source.iq_loss().expect("new run").read;
    read_first_block(&mut source, &mut receiver, 6);
    let first = source.iq_loss().expect("first read").read;
    assert_eq!(
        first.since(restarted),
        crate::IqLoss {
            driver: 6,
            bridge: 0
        }
    );
}

// A bias edit keeps the run but drops what is queued, like a retune.
#[test]
fn airspy_bias_edit_moves_the_read_marker_past_the_blocks_it_drops() {
    let (mut device, slot) = pending();
    let mut stream = slot.expect("live");
    let callback = device.callbacks.last_mut().expect("started");
    assert!(callback(&Samples::Float32(&[0.5; 4]), 13));
    // Fill the queue, then lose three pairs that never reach it.
    for _ in 2..BLOCK_CHANNEL_BOUND {
        deliver(&mut device, 1, 0.25);
    }
    deliver(&mut device, 3, 0.5);
    stream.pause();
    let counted = stream.losses.snapshot().live;
    assert_eq!(
        counted,
        crate::IqLoss {
            driver: 13,
            bridge: 3
        }
    );
    assert_eq!(stream.read_loss, counted);
    stream.resume(true);
    settle(&mut device, &mut stream, true);
    deliver(&mut device, 1, 0.25);
    assert!(read(&mut stream).is_some());
    assert_eq!(stream.read_loss, counted);
}
