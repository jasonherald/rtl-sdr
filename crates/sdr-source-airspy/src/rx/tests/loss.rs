//! The shutdown total is per driver run, while the UI follows a Play session.
use super::*;
use crate::diagnostics::End;
use libairspy_rs::{RxStopReason, TransferError};

fn finished(total: u64) -> End {
    End {
        reason: Some(RxStopReason::Requested),
        dropped_samples: Some(total),
        ..Default::default()
    }
}

#[test]
fn airspy_final_driver_total_includes_callback_deltas_and_never_reduces_loss() {
    for (final_total, expected) in [(None, 13), (Some(0), 13), (Some(13), 13), (Some(30), 30)] {
        let mut source = live_adapter();
        let receiver = source.test_receiver.as_mut().expect("mock");
        assert!(receiver.callbacks[0](&Samples::Float32(&[0.5; 4]), 13));
        receiver.after_join = final_total.map(finished);
        assert_eq!(source.iq_loss().expect("live").total().driver, 13);
        source.stop().expect("stop");
        source.stop().expect("repeat stop");
        let end = source.iq_loss().expect("final");
        assert_eq!(end.total().driver, expected);
        assert_eq!(end.queued.driver, 13);
        assert_eq!(end.total().bridge, 0);
    }
}

#[test]
fn airspy_terminal_overrun_survives_disconnect_and_failed_receiver_off() {
    let mut source = live_adapter();
    let receiver = source.test_receiver.as_mut().expect("mock");
    receiver.failed_stop = true;
    receiver.after_join = Some(End {
        reason: Some(RxStopReason::Transfer(TransferError::Disconnected)),
        ..finished(65_536)
    });
    let err = source
        .stop()
        .expect_err("RX and cleanup failed")
        .to_string();
    assert!(err.contains("disconnected") && err.contains("OFF unconfirmed"));
    let end = source.iq_loss().expect("loss report");
    assert_eq!(end.total().driver, 65_536);
    assert_eq!(end.queued.driver, 0);
}

#[test]
fn airspy_failed_restart_never_reuses_the_previous_runs_total() {
    for rollback_fails in [false, true] {
        let mut source = live_adapter();
        let receiver = source.test_receiver.as_mut().expect("mock");
        receiver.after_join = Some(finished(19));
        receiver.fail_start.extend([true, rollback_fails]);
        source.tune(107_000_000.0).expect_err("restart failed");
        assert_eq!(source.iq_loss().expect("paused").total().driver, 19);
        if !rollback_fails {
            let receiver = source.test_receiver.as_mut().expect("restored");
            settle(
                receiver,
                source.stream.as_mut().expect("restored stream"),
                false,
            );
            deliver(receiver, 2, 0.25);
            receiver.after_join = Some(finished(11));
        }
        source.stop().expect("close");
        assert_eq!(
            source.iq_loss().expect("final").total().driver,
            if rollback_fails { 19 } else { 30 }
        );
    }
}

#[test]
fn airspy_driver_final_and_bridge_overrun_survive_rate_change_separately() {
    let mut source = live_adapter();
    let receiver = source.test_receiver.as_mut().expect("mock");
    for _ in 1..BLOCK_CHANNEL_BOUND {
        deliver(receiver, 1, 0.25);
    }
    assert!(receiver.callbacks[0](&Samples::Float32(&[0.5; 6]), 8));
    receiver.after_join = Some(finished(25));
    source.set_sample_rate(10_000_000.0).expect("new rate");
    let snapshot = source.iq_loss().expect("previous run");
    assert_eq!(snapshot.total().driver, 25);
    // Three pairs on the full queue and one racing the stop.
    assert_eq!(snapshot.total().bridge, 4);
    assert_eq!(snapshot.queued.driver, 0);
    let receiver = source.test_receiver.as_mut().expect("mock");
    settle(receiver, source.stream.as_mut().expect("new run"), false);
    assert!(receiver.callbacks[1](&Samples::Float32(&[0.5; 4]), 6));
    receiver.after_join = Some(finished(7));
    assert_eq!(
        source
            .read_samples(&mut [Complex::default()], std::time::Duration::ZERO)
            .expect("read")
            .sample_count(),
        1
    );
    let current = source.iq_loss().expect("read loss");
    assert_eq!(current.read.driver, 14);
    assert_eq!(current.total().driver, 31);
    assert_eq!(current.unplaced_driver, 17);
    source.stop().expect("stop");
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
    receiver.after_join = Some(finished(8 + 11 + 3 + 5));
    crate::diagnostics::pause(&mut receiver, &stream.losses).expect("join");
    assert_eq!(stream.losses.snapshot().total().driver, 3 + 5);
}

#[test]
fn airspy_stop_during_settling_excludes_terminal_overruns() {
    let mut source = live_adapter();
    let receiver = source.test_receiver.as_mut().expect("mock");
    receiver.after_join = Some(finished(23));
    source.tune(107_000_000.0).expect("retune");
    let receiver = source.test_receiver.as_mut().expect("new run");
    // The board buffer and this first short settling transfer are discarded.
    deliver(receiver, 1, 0.0);
    deliver(receiver, 64, 0.0);
    receiver.after_join = Some(finished(65_536));
    source.stop().expect("stop before any accepted delivery");
    let end = source.iq_loss().expect("session");
    assert_eq!(end.total().driver, 23);
    assert_eq!(end.live.driver, 0);
}

/// One delivered block that reports `driver` pairs lost before it.
fn report_loss(source: &mut AirspySource, driver: u64) {
    let receiver = source.test_receiver.as_mut().expect("mock");
    let callback = receiver.callbacks.last_mut().expect("started");
    assert!(callback(&Samples::Float32(&[0.5; 4]), driver));
}

fn read_everything_queued(source: &mut AirspySource) {
    let mut out = vec![Complex::default(); 65_536];
    while source
        .read_samples(&mut out, Duration::ZERO)
        .expect("read")
        .sample_count()
        != 0
    {}
}

/// The first block of a settled run, read by the app.
fn read_first_block(source: &mut AirspySource, driver: u64) {
    let receiver = source.test_receiver.as_mut().expect("mock");
    settle(receiver, source.stream.as_mut().expect("new run"), false);
    report_loss(source, driver);
    let read = source
        .read_samples(&mut [Complex::default()], Duration::ZERO)
        .expect("read");
    assert_eq!(read.sample_count(), 1);
}

/// Loses pairs somewhere along the stream of a running adapter.
type Lose = fn(&mut AirspySource);

// A scan takes `read` right after its retune and requires every later read
// to show the same value (#1184).
#[test]
fn airspy_retune_starts_the_read_marker_at_the_loss_already_counted() {
    let earlier: [(&str, Lose); 4] = [
        ("read before the retune", |source| {
            report_loss(source, 13);
            read_everything_queued(source);
        }),
        ("still queued at the retune", |source| {
            report_loss(source, 13);
        }),
        ("dropped at a full queue", |source| {
            let receiver = source.test_receiver.as_mut().expect("mock");
            for _ in 1..BLOCK_CHANNEL_BOUND {
                deliver(receiver, 1, 0.25);
            }
            deliver(receiver, 3, 0.5);
        }),
        // No block carries a total the driver reports only at the join.
        ("partly reported when the old run ended", |source| {
            report_loss(source, 13);
            let receiver = source.test_receiver.as_mut().expect("mock");
            receiver.after_join = Some(finished(13 + 19));
        }),
    ];
    for (case, lose) in earlier {
        let mut source = live_adapter();
        lose(&mut source);
        source.tune(107_000_000.0).expect("retune");
        let restarted = source.iq_loss().expect("new run");
        assert_ne!(restarted.live, crate::IqLoss::default(), "{case}");
        assert_eq!(restarted.read, restarted.live, "{case}");
        read_first_block(&mut source, 0);
        let first = source.iq_loss().expect("first read");
        assert_eq!(first.read, restarted.read, "{case}");
    }
}

#[test]
fn airspy_loss_with_the_first_block_of_a_run_moves_the_read_marker_by_that_loss() {
    let mut source = live_adapter();
    report_loss(&mut source, 13);
    source.tune(107_000_000.0).expect("retune");
    let restarted = source.iq_loss().expect("new run").read;
    read_first_block(&mut source, 6);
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
