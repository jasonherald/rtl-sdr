use super::*;

/// The reader stalls and its own OFF request fails. At the join a worker
/// is found panicked and the cancelled transfer has not drained. The
/// owner's OFF request fails too, and so does the one that the adapter
/// sends to find out. The simulated radio cannot script the late panic or
/// the cancellation timeout.
#[test]
fn airspy_join_surfaces_late_panic_cancellation_timeout_and_failed_off_once() {
    let (mut device, _stream) = started();
    device.ending = Ending {
        late_panic: true,
        off_failures: 3,
        drain_timed_out: true,
        ..Ending::of(RxStopReason::Transfer(TransferError::Stall))
    };
    let error = Session::new(device, None)
        .finish(true, None, None)
        .expect_err("unconfirmed stop")
        .to_string();
    for detail in [
        "stalled",
        "worker panicked",
        "cancellation timed out",
        "OFF unconfirmed",
    ] {
        assert_eq!(error.matches(detail).count(), 1, "{error}");
    }
    // All three requests failed in the same way.
    assert!(!error.contains("first OFF failure"), "{error}");
}

/// The two worker panics, and what the user reads for each. The simulated
/// radio cannot produce a panic of the reader. That of the consumer is
/// also in `tests/simulated/outcomes.rs`, on the driver.
const PANICS: [(RxStopReason, &str); 2] = [
    (RxStopReason::ReaderPanicked, "USB reader panicked"),
    (RxStopReason::ConsumerPanicked, "sample consumer panicked"),
];

/// A run that a worker panic ends, with this many failed receiver-OFF
/// requests from then on.
fn panicking(reason: RxStopReason, off_failures: usize) -> (Mock, Stream) {
    let (mut device, stream) = started();
    device.ending = Ending {
        off_failures,
        ..Ending::of(reason)
    };
    (device, stream)
}

/// How often the owner asked the mock to stop.
fn stops(device: &Mock) -> usize {
    let events = device.events.borrow();
    events.iter().filter(|event| **event == "stop").count()
}

/// The driver's stop reports a worker panic whatever its OFF request did.
/// No OFF request failed here, so receiver OFF is not in doubt and the
/// stop is not repeated.
#[test]
fn worker_panic_with_acknowledged_off_is_a_receiver_failure() {
    for (reason, named) in PANICS {
        for found_at_the_stop in [false, true] {
            let case = format!("{reason:?}, found at the stop: {found_at_the_stop}");
            let (mut device, mut stream) = panicking(reason, 0);
            if !found_at_the_stop {
                device.end_run();
                let read = stream.read_run(&device, &mut [Complex::default()], Duration::ZERO);
                assert!(
                    matches!(&read, Err(SourceError::ReadFailed(why)) if why.contains(named)),
                    "{case}: {read:?}"
                );
            }
            let (why, cleanup) = crate::diagnostics::join(&mut device, None, None);
            assert_eq!(cleanup, Ok(()), "{case}");
            let why = why.expect("panicked");
            assert_eq!(why.matches("panicked").count(), 1, "{case}: {why}");
            assert_eq!(stops(&device), 1, "{case}");
        }

        let (device, _stream) = panicking(reason, 0);
        let error = Session::new(device, None)
            .finish(true, None, None)
            .expect_err("panicked");
        assert!(
            matches!(&error, SourceError::RxTerminated(why)
                if why.contains(named) && why.matches("panicked").count() == 1),
            "{reason:?}: {error}"
        );
    }
}

/// An OFF request failed before the workers were joined, and the stop
/// that reports the panic does not say whether a later one worked. The
/// adapter asks once more, and that answer counts.
#[test]
fn worker_panic_after_a_failed_off_request_asks_once_more() {
    for (reason, named) in PANICS {
        // The run's own request fails, or that of the stop as well.
        for off_failures in [1, 2] {
            let case = format!("{reason:?}, {off_failures} failed OFF");
            let (mut device, _stream) = panicking(reason, off_failures);
            let (_, cleanup) = crate::diagnostics::join(&mut device, None, None);
            assert_eq!(cleanup, Ok(()), "{case}");
            assert_eq!(stops(&device), 2, "{case}");

            let (device, _stream) = panicking(reason, off_failures);
            let error = Session::new(device, None)
                .finish(true, None, None)
                .expect_err("panicked");
            assert!(
                matches!(&error, SourceError::RxTerminated(why) if why.contains(named)),
                "{case}: {error}"
            );
        }
    }
}

#[test]
fn worker_panic_with_failed_off_reports_both() {
    for (reason, named) in PANICS {
        // The run's own request, that of the stop, and the one that the
        // adapter sends to find out.
        let (device, _stream) = panicking(reason, 3);
        let error = Session::new(device, None)
            .finish(true, None, None)
            .expect_err("panicked, and OFF unconfirmed");
        assert!(
            matches!(&error, SourceError::ReadFailed(why)
                if why.contains(named)
                    && why.matches("panicked").count() == 1
                    && why.matches("OFF unconfirmed").count() == 1
                    && !why.contains("first OFF failure")),
            "{reason:?}: {error}"
        );
    }
}

/// A retune joins the run before it changes the setting, so it can be the
/// first to meet the panic.
#[test]
fn a_retune_that_meets_a_worker_panic_reports_the_panic_alone() {
    let (previous, requested) = TARGETS[0];
    for (reason, named) in PANICS {
        let (mut device, stream) = panicking(reason, 0);
        let mut slot = Some(stream);
        let error = Stream::change(&mut slot, &mut device, asked(previous), asked(requested))
            .expect_err("the run has ended");
        assert!(
            matches!(&error, SourceError::TuneRestoreFailed { restore, .. }
                if restore.contains(named) && !restore.contains("OFF unconfirmed")),
            "{reason:?}: {error}"
        );
        assert!(slot.is_none());
        assert_eq!(device.changes, []);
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
    Stream::change(&mut slot, &mut device, asked(previous), asked(next)).expect("retune");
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
