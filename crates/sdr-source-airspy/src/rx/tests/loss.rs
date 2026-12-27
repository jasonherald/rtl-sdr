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
