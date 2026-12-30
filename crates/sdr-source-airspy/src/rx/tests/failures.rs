use super::*;

/// The reader stalls and its own OFF request fails. At the join a worker
/// is found panicked, the cancelled transfer has not drained, and the
/// owner's OFF request fails too. The simulated radio cannot script the
/// late panic or the cancellation timeout.
#[test]
fn airspy_join_surfaces_late_panic_cancellation_timeout_and_failed_off_once() {
    let (mut device, _stream) = started();
    device.ending = Ending {
        late_panic: true,
        off_failures: 2,
        drain_timed_out: true,
        ..Ending::of(RxStopReason::Transfer(TransferError::Stall))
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
        "first OFF failure",
    ] {
        assert_eq!(error.matches(detail).count(), 1, "{error}");
    }
}

/// The one stop reason that the simulated radio cannot produce. The others
/// are in `tests/simulated/outcomes.rs`.
#[test]
fn reader_panic_is_the_cause_and_is_reported_once() {
    for (found_at_the_stop, off_failures) in [(false, 0), (false, 1), (true, 0), (true, 1)] {
        let case = format!("found at the stop: {found_at_the_stop}, {off_failures} failed OFF");
        let (mut device, mut stream) = started();
        device.ending = Ending {
            off_failures,
            ..Ending::of(RxStopReason::ReaderPanicked)
        };
        if !found_at_the_stop {
            device.end_run();
            let read = stream.read_run(&device, &mut [Complex::default()], Duration::ZERO);
            assert!(
                matches!(&read, Err(SourceError::ReadFailed(why)) if why.contains("USB reader panicked")),
                "{case}: {read:?}"
            );
        }
        // The driver's stop reports the panic, never a clean stop. The
        // adapter still reads that report as an unconfirmed OFF (#1097),
        // so this test does not look at the rest of the text.
        let error = Session::new(device, None)
            .finish(true, None)
            .expect_err("panicked")
            .to_string();
        assert_eq!(
            error.matches("USB reader panicked").count(),
            1,
            "{case}: {error}"
        );
        assert_eq!(error.matches("panicked").count(), 1, "{case}: {error}");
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
