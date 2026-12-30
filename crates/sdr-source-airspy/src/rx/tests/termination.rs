//! Lifecycle coverage using the callback and control mock, without USB.
use super::*;

/// The driver records why a stream ended before it reports that the stream
/// is not running, so no real stream stops without a reason. The endings
/// that it can produce are in `tests/simulated/outcomes.rs`. These texts
/// are what the adapter says if a driver ever stops without one, and this
/// is the only test of them.
#[test]
fn defensive_fallbacks_name_a_stop_that_the_driver_did_not_explain() {
    let (old, new) = TARGETS[0];

    // A read. An empty queue on a live stream only waits.
    let (mut device, mut stream) = started();
    let mut out = [Complex::default()];
    let live = stream.read_run(&device, &mut out, Duration::ZERO);
    assert_eq!(live.expect("live queue"), 0);
    assert!(!stream.reported);
    device.unexplained_stop = true;
    let error = stream
        .read_run(&device, &mut out, Duration::ZERO)
        .expect_err("stopped");
    assert!(
        matches!(&error, SourceError::ReadFailed(why) if why.contains("without a termination report")),
        "{error}"
    );
    assert!(stream.reported);

    // A restart, and the restart of its rollback.
    let (mut device, mut slot) = pending();
    device.unexplained_stop = true;
    let error =
        Stream::change(&mut slot, &mut device, asked(old), asked(new)).expect_err("stopped");
    assert!(
        matches!(&error, SourceError::TuneRestoreFailed { tune, restore }
            if tune.contains("ended during restart") && restore.contains("ended during restart")),
        "{error}"
    );

    // A start.
    let device = Mock {
        unexplained_stop: true,
        ..Mock::default()
    };
    let error = Session::new(device, None)
        .start(false, |_| Ok(2_500_000), Stream::start)
        .err()
        .expect("stopped");
    assert!(
        error.to_string().contains("stopped during startup"),
        "{error}"
    );
}

/// More reads than `live_adapter` leaves blocks unread.
const QUEUED_READS: usize = 4;

#[test]
fn airspy_halted_callback_never_delivers_stale_partial_iq() {
    let (mut receiver, mut source) = live_adapter();
    assert!(!receiver.callbacks[0](&Samples::Int16(&[1, 2]), 0));
    // The driver records a callback stop once the callback has returned.
    // This read comes first, and says what a read after it says
    // (`tests/simulated/format.rs`).
    receiver.ending = Ending::of(RxStopReason::Callback);
    let err =
        read_now(&mut source, &receiver, &mut [Complex::default()]).expect_err("terminated RX");
    assert!(
        matches!(&err, SourceError::ReadFailed(why)
            if why == "Airspy RX ended. unexpected sample format"),
        "{err}"
    );
    // The read has reported the end, so the stop does not repeat it.
    stop(&mut source, receiver).expect("clean stop");
}

/// The callback can still run while the owner stops the run. A block of
/// the wrong format that arrives then ends the run as one that arrives
/// earlier does, and reads the same. The driver keeps the first reason
/// that it records, which is the callback's stop or the owner's,
/// whichever of the two threads gets there first.
#[test]
fn a_format_halt_during_the_stop_or_the_pause_is_still_named() {
    const FORMAT: &str = "Airspy RX ended. unexpected sample format";
    for recorded_first in [RxStopReason::Callback, RxStopReason::Requested] {
        let racing = || {
            let (mut receiver, source) = live_adapter();
            receiver.late = Late::Int16;
            receiver.ending = Ending::of(recorded_first);
            (receiver, source)
        };

        let (receiver, mut source) = racing();
        let err = stop(&mut source, receiver).expect_err("ended RX");
        assert_eq!(err.to_string(), FORMAT, "{recorded_first:?}");

        let (mut receiver, mut source) = racing();
        let (old, new) = TARGETS[0];
        let err = Stream::change(&mut source.stream, &mut receiver, asked(old), asked(new))
            .expect_err("ended RX");
        assert!(
            matches!(&err, SourceError::TuneRestoreFailed { restore, .. } if restore == FORMAT),
            "{recorded_first:?}: {err}"
        );
    }
}

#[test]
fn airspy_failed_restart_and_failed_rollback_leave_no_stream() {
    let unplugged = Ending::of(RxStopReason::Transfer(TransferError::Disconnected));
    for immediate_exit in [true, false] {
        let (mut device, mut slot) = pending();
        if immediate_exit {
            // The restart and the restart of the rollback both lose the
            // receiver as soon as they have started.
            device.dies_at_start = Some(unplugged);
        } else {
            device.fail_start.extend([true, true]);
        }
        let (old, new) = TARGETS[0];
        let err = Stream::change(&mut slot, &mut device, asked(old), asked(new))
            .expect_err("terminated RX");
        let expected = "Could not start reception";
        let lost = match &err {
            SourceError::Disconnected { cause } => cause.contains("disconnected"),
            SourceError::TuneRestoreFailed { tune, restore } => {
                assert!(tune.contains(expected) && restore.contains(expected));
                false
            }
            other => unreachable!("{other}"),
        };
        assert_eq!(lost, immediate_exit, "{err}");
        assert_eq!(device.changes, [new, old]);
        assert!(slot.is_none());
    }
}

#[test]
fn airspy_stop_keeps_final_queue_loss_and_clears_gain_even_on_failed_finish() {
    for failed_stop in [false, true] {
        let (mut receiver, mut source) = live_adapter();
        source.gain.confirmed = Some(source.gain.preference);
        receiver.ending.off_failures = usize::from(failed_stop);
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
            // The reader stalls. Its own OFF request and the owner's both
            // fail, or neither does.
            receiver.ending = Ending {
                off_failures: if failed_stop { 2 } else { 0 },
                ..Ending::of(RxStopReason::Transfer(TransferError::Stall))
            };
            receiver.end_run();
            if read_first {
                // What was queued is still delivered. The read after it
                // reports the failure.
                let mut out = vec![Complex::default(); 65_536];
                let error = (0..QUEUED_READS)
                    .find_map(|_| read_now(&mut source, &receiver, &mut out).err())
                    .expect("terminated RX");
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
