use super::*;

#[test]
fn airspy_transfer_failure_survives_a_clean_join_and_restart_gets_a_fresh_report() {
    use libairspy_rs::{RxStopReason, TransferError};
    for (error, detail) in [
        (TransferError::Disconnected, "disconnected"),
        (TransferError::Stall, "stalled"),
    ] {
        let mut device = Mock::default();
        let mut stream = Stream::start(&mut device, 2_500_000).expect("open mock RX");
        device.report.reason = Some(RxStopReason::Transfer(error));
        device.callbacks.clear();
        let err = stream
            .read_run(&device, &mut [Complex::default()], Duration::ZERO)
            .expect_err("receive failure");
        assert!(err.to_string().contains(detail));
        assert!(stream.reported);
        let (reason, cleanup) = crate::diagnostics::join(&mut device, Some(&stream.losses));
        assert!(reason.expect("first stop cause").contains(detail));
        assert!(cleanup.is_ok());
        let mut fresh = Stream::start(&mut device, 2_500_000).expect("restart RX");
        assert!(device.end().reason.is_none());
        assert!(!fresh.reported);
        assert_eq!(
            fresh
                .read_run(&device, &mut [Complex::default()], Duration::ZERO)
                .expect("read after restart"),
            0
        );
        Session::new(device, None)
            .finish(true, None)
            .expect("clean stop");
    }
}

#[test]
fn airspy_join_surfaces_late_panic_cancellation_timeout_and_failed_off_once() {
    use libairspy_rs::{RxStopReason, TransferError};
    let report = crate::diagnostics::End {
        reason: Some(RxStopReason::Transfer(TransferError::Stall)),
        worker_panicked: true,
        off_error: Some("automatic OFF failed".into()),
        drain_timed_out: true,
        ..Default::default()
    };
    let device = Mock {
        after_join: Some(report),
        failed_stop: true,
        ..Mock::default()
    };
    let error = Session::new(device, None)
        .finish(true, None)
        .expect_err("unconfirmed stop")
        .to_string();
    for detail in [
        "stalled",
        "worker panicked",
        "cancellation timed out",
        "OFF unconfirmed",
        "automatic OFF failed",
    ] {
        assert_eq!(error.matches(detail).count(), 1, "{error}");
    }
}

#[test]
fn airspy_user_stop_preserves_unread_failure_and_successful_off_retry_is_quiet() {
    use libairspy_rs::RxStopReason;
    for reason in [
        RxStopReason::Requested,
        RxStopReason::ReaderPanicked,
        RxStopReason::ConsumerPanicked,
    ] {
        let device = Mock {
            after_join: Some(crate::diagnostics::End {
                reason: Some(reason),
                worker_panicked: reason != RxStopReason::Requested,
                off_error: Some("recovered".into()),
                ..Default::default()
            }),
            ..Mock::default()
        };
        let result = Session::new(device, None).finish(true, None);
        if reason == RxStopReason::Requested {
            result.expect("successful OFF retry");
        } else {
            assert!(
                matches!(result, Err(SourceError::RxTerminated(why)) if why.contains("panicked"))
            );
        }
    }
}

#[test]
fn airspy_queue_loss_spans_retunes_but_a_new_session_starts_clean() {
    use sdr_pipeline::source_manager::IqLoss;
    let mut device = Mock::default();
    let mut stream = Stream::start(&mut device, 2_500_000).expect("open");
    stream.resume(false);
    settle(&mut device, &mut stream, false);
    let send = device.callbacks.last_mut().expect("consumer");
    for _ in 0..BLOCK_CHANNEL_BOUND {
        assert!(send(&Samples::Float32(&[0.0; 4]), 0));
    }
    assert!(send(&Samples::Float32(&[0.0; 10]), 123));
    let totals = Arc::clone(&stream.losses);
    let mut slot = Some(stream);
    let (previous, next) = TARGETS[0];
    Stream::change(&mut slot, &mut device, previous, next).expect("retune");
    // Mock::stop also simulates one final callback racing the join.
    assert_eq!(
        totals.snapshot().total(),
        IqLoss {
            driver: 123,
            bridge: 6
        }
    );
    let mut next = slot.expect("new stream");
    settle(&mut device, &mut next, false);
    let send = device.callbacks.last_mut().expect("new consumer");
    assert!(send(&Samples::Float32(&[0.0; 2]), 7));
    assert_eq!(
        totals.snapshot().total(),
        IqLoss {
            driver: 130,
            bridge: 6
        }
    );
    device.stop().expect("stop");
    let fresh = Stream::start(&mut device, 2_500_000).expect("fresh");
    assert_eq!(fresh.losses.snapshot().total(), IqLoss::default());
}
