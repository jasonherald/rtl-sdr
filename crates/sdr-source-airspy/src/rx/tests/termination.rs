//! Lifecycle coverage using the callback and control mock, without USB.
use super::*;
use crate::diagnostics::End;
use libairspy_rs::{RxStopReason, TransferError};

fn stalled() -> End {
    End {
        reason: Some(RxStopReason::Transfer(TransferError::Stall)),
        ..Default::default()
    }
}

#[test]
fn airspy_empty_live_queue_waits_but_a_missing_worker_or_report_fails() {
    for disconnected in [true, false] {
        let mut device = Mock::default();
        let mut stream = Stream::start(&mut device, 2_500_000).expect("start");
        let mut out = [Complex::default()];
        assert_eq!(
            stream
                .read_run(&device, &mut out, Duration::ZERO)
                .expect("live queue"),
            0
        );
        assert!(!stream.reported);
        if disconnected {
            device.callbacks.clear();
        } else {
            device.stopped = true;
        }
        let error = stream
            .read_run(&device, &mut out, Duration::ZERO)
            .expect_err("terminated RX");
        assert!(
            matches!(error, SourceError::ReadFailed(why) if why.contains("without a termination report"))
        );
        assert!(stream.reported);
    }
}

#[test]
fn airspy_dead_callback_never_delivers_stale_partial_iq() {
    let (mut receiver, mut source) = live_adapter();
    assert!(!receiver.callbacks[0](&Samples::Int16(&[1, 2]), 0));
    let err =
        read_now(&mut source, &receiver, &mut [Complex::default()]).expect_err("terminated RX");
    assert!(matches!(err, SourceError::ReadFailed(why) if why.contains("sample format")));
    stop(&mut source, receiver).expect("clean stop");
}

#[test]
fn airspy_failed_restart_and_failed_rollback_leave_no_stream() {
    for immediate_exit in [true, false] {
        let (mut device, mut slot) = pending();
        device.stopped = immediate_exit;
        if !immediate_exit {
            device.fail_start.extend([true, true]);
        }
        let (old, new) = TARGETS[0];
        let err = Stream::change(&mut slot, &mut device, old, new).expect_err("terminated RX");
        let expected = if immediate_exit {
            "ended during restart".to_owned()
        } else {
            SourceError::NotRunning.to_string()
        };
        assert!(
            matches!(err, SourceError::TuneRestoreFailed { tune, restore }
            if tune.contains(&expected) && restore.contains(&expected))
        );
        assert_eq!(device.changes, [new, old]);
        assert!(slot.is_none());
    }
}

#[test]
fn airspy_stop_keeps_final_queue_loss_and_clears_gain_even_on_failed_finish() {
    for failed_stop in [false, true] {
        let (mut receiver, mut source) = live_adapter();
        source.gain.confirmed = Some(source.gain.preference);
        receiver.failed_stop = failed_stop;
        // One block remains queued in live_adapter. Fill all other slots
        // before Mock::stop injects a final one-pair callback.
        for _ in 1..BLOCK_CHANNEL_BOUND {
            deliver(&mut receiver, 2, 0.25);
        }
        assert_eq!(source.iq_loss().expect("loss totals").total().bridge, 0);
        let result = stop(&mut source, receiver);
        if failed_stop {
            assert!(
                matches!(result, Err(SourceError::ReadFailed(why)) if why.contains("OFF unconfirmed"))
            );
        } else {
            result.expect("successful finish");
        }
        assert!(source.stream.is_none() && source.gain.confirmed.is_none());
        assert!(matches!(
            source.read_samples(&mut [Complex::default()], std::time::Duration::ZERO),
            Err(SourceError::NotRunning)
        ));
        source.stop().expect("idempotent");
        assert_eq!(source.iq_loss().expect("loss totals").total().bridge, 1);
    }
}

#[test]
fn airspy_stop_reports_only_unread_failures_and_always_reports_cleanup() {
    for read_first in [false, true] {
        for failed_stop in [false, true] {
            let (mut receiver, mut source) = live_adapter();
            receiver.report = stalled();
            receiver.failed_stop = failed_stop;
            if read_first {
                source
                    .stream
                    .as_ref()
                    .expect("running stream")
                    .dead
                    .store(true, Ordering::Release);
                let error = read_now(&mut source, &receiver, &mut [Complex::default()])
                    .expect_err("terminated RX");
                assert!(error.to_string().contains("stalled"));
            }
            let result = stop(&mut source, receiver);
            let error = result.map_or_else(|e| e.to_string(), |()| String::new());
            assert_eq!(error.matches("stalled").count(), usize::from(!read_first));
            assert_eq!(
                error.matches("OFF unconfirmed").count(),
                usize::from(failed_stop)
            );
            assert!(source.stream.is_none());
        }
    }
}

#[test]
fn airspy_missing_session_still_retires_the_reader() {
    let (_, mut source) = live_adapter();
    assert!(matches!(
        source.read_samples(&mut [Complex::default()], std::time::Duration::ZERO),
        Err(SourceError::NotRunning)
    ));
    source.stop().expect("clean stop");
    assert!(source.stream.is_none());
    source.stop().expect("clean stop");
}

#[test]
fn airspy_partial_reads_keep_the_loss_position_of_their_own_block() {
    let (mut receiver, mut source) = live_adapter();
    assert!(receiver.callbacks[0](&Samples::Float32(&[0.25; 4]), 19));
    let mut out = vec![Complex::default(); 65_536];
    for expected in [65_528, 65_536] {
        assert_eq!(
            read_now(&mut source, &receiver, &mut out).expect("queued samples"),
            expected
        );
        let loss = source.iq_loss().expect("loss totals");
        assert_eq!(loss.read.driver, 0);
        assert_eq!(loss.queued.driver, 19);
    }
    for _ in 0..2 {
        assert_eq!(
            read_now(&mut source, &receiver, &mut out[..1]).expect("partial read"),
            1
        );
        assert_eq!(source.iq_loss().expect("loss totals").read.driver, 19);
    }
}
