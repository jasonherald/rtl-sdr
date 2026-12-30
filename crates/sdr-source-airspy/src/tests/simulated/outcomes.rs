//! One case per way the driver can end a stream: what it reports, and what
//! the adapter makes of that at the stop. A panic of the USB reader is the
//! one reason that the simulated radio cannot script. It is in
//! `rx/tests/failures.rs`, on the mock.
use super::*;
use crate::bias::{BiasDevice, Session};
use crate::diagnostics;
use crate::rx::{Receiver, Stream};
use libairspy_rs::{Device, RxRetryCause, RxStopReason};

/// What the sample callback does with a block.
#[derive(Clone, Copy, PartialEq)]
enum Consumer {
    Keeps,
    Stops,
    Panics,
}

/// One way a run ends.
struct Outcome {
    reason: RxStopReason,
    consumer: Consumer,
    /// Ends a stream that is running. The owner's stop needs nothing here.
    script: fn(&SimulatedRadio),
    /// What the user reads. The owner's stop has no cause.
    cause: Option<&'static str>,
}

/// The reader gives up at the failure after its last retry. The driver
/// retries 64 times (`MAX_BULK_RETRIES`, which it does not export).
const FAILURES_TO_THE_RETRY_LIMIT: usize = 65;

const OUTCOMES: [Outcome; 7] = [
    Outcome {
        reason: RxStopReason::Requested,
        consumer: Consumer::Keeps,
        script: |_| {},
        cause: None,
    },
    Outcome {
        reason: RxStopReason::Callback,
        consumer: Consumer::Stops,
        script: |radio| radio.queue_blocks(1),
        cause: Some("sample callback stopped"),
    },
    Outcome {
        reason: RxStopReason::ConsumerPanicked,
        consumer: Consumer::Panics,
        script: |radio| radio.queue_blocks(1),
        cause: Some("sample consumer panicked"),
    },
    Outcome {
        reason: RxStopReason::Transfer(TransferError::Disconnected),
        consumer: Consumer::Keeps,
        script: |radio| radio.fail_stream(TransferError::Disconnected),
        cause: Some("USB device disconnected"),
    },
    Outcome {
        reason: RxStopReason::Transfer(TransferError::Stall),
        consumer: Consumer::Keeps,
        script: |radio| radio.fail_stream(TransferError::Stall),
        cause: Some("USB endpoint stalled"),
    },
    Outcome {
        reason: RxStopReason::Transfer(TransferError::InvalidArgument),
        consumer: Consumer::Keeps,
        script: |radio| radio.fail_stream(TransferError::InvalidArgument),
        cause: Some("USB transfer failed"),
    },
    Outcome {
        reason: RxStopReason::RetryLimit(RxRetryCause::Transfer(TransferError::Fault)),
        consumer: Consumer::Keeps,
        script: |radio| {
            for _ in 0..FAILURES_TO_THE_RETRY_LIMIT {
                radio.fail_stream(TransferError::Fault);
            }
        },
        cause: Some("USB retry limit reached"),
    },
];

impl Outcome {
    fn ends_by_itself(&self) -> bool {
        self.reason != RxStopReason::Requested
    }

    fn unplugged(&self) -> bool {
        self.reason == RxStopReason::Transfer(TransferError::Disconnected)
    }

    fn panics(&self) -> bool {
        self.consumer == Consumer::Panics
    }

    /// Whether receiver OFF is unconfirmed after the owner's stop. The
    /// owner's own OFF request is the first one of a requested stop. A run
    /// that ends by itself has asked for OFF before, and the stop asks once
    /// more if that failed. After a panic the stop reports the panic
    /// whatever its request did, so the adapter then asks a third time.
    fn stop_leaves_off_unconfirmed(&self, off_failures: usize) -> bool {
        off_failures > usize::from(self.ends_by_itself()) + usize::from(self.panics())
    }
}

#[allow(
    clippy::panic,
    reason = "a consumer that panics is one of the outcomes"
)]
fn consume(consumer: Consumer) -> bool {
    match consumer {
        Consumer::Keeps => true,
        Consumer::Stops => false,
        Consumer::Panics => panic!("the sample consumer panics in this test"),
    }
}

/// Run a stream to this outcome. The next `fail_off` receiver-OFF requests
/// fail. A run that ends by itself has stopped streaming and has sent its
/// own OFF request when this returns, so the owner's stop finds the same
/// state on every run of the test.
fn run_to(outcome: &Outcome, fail_off: usize) -> Result<(SimulatedRadio, Device), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut device = radio.open();
    let consumer = outcome.consumer;
    device
        .run(move |_, _| consume(consumer))
        .map_err(|error| SourceError::OpenFailed(error.to_string()))?;
    radio.take_requests();
    for _ in 0..fail_off {
        radio.fail_next(Command::ReceiverMode, TransferError::Fault);
    }
    (outcome.script)(&radio);
    if outcome.ends_by_itself() {
        let deadline = Instant::now() + WAIT;
        while device.streaming() || requests_of(&radio, Command::ReceiverMode).next().is_none() {
            assert!(Instant::now() < deadline, "{:?}", outcome.reason);
            std::thread::sleep(POLL);
        }
    }
    Ok((radio, device))
}

/// The driver's report, as the adapter holds it once the workers are
/// joined. The join waits for an OFF request that the reader is still
/// sending, so the report is complete then.
#[test]
fn every_stop_reason_is_reported_as_the_driver_recorded_it() -> Result<(), SourceError> {
    for outcome in &OUTCOMES {
        for fail_off in [0, 1] {
            let (_radio, mut device) = run_to(outcome, fail_off)?;
            let case = format!("{:?}, {fail_off} failed OFF", outcome.reason);
            assert_eq!(device.streaming(), !outcome.ends_by_itself(), "{case}");
            let (why, _) = diagnostics::join(&mut device, None, None);
            match (outcome.cause, why.as_deref()) {
                (None, None) => {}
                (Some(expected), Some(why)) => assert!(why.contains(expected), "{case}"),
                (expected, why) => assert_eq!(why, expected, "{case}"),
            }
            let end = device.end();
            assert_eq!(end.reason, Some(outcome.reason), "{case}");
            assert_eq!(end.worker_panicked, outcome.panics(), "{case}");
            assert_eq!(end.off_error.is_some(), fail_off > 0, "{case}");
            assert!(!end.drain_timed_out, "{case}");
            // Nothing overran in these runs, and the driver says so.
            assert_eq!(end.dropped_samples, Some(0), "{case}");
        }
    }
    Ok(())
}

#[test]
fn every_outcome_at_the_stop_names_its_cause_once_and_an_unconfirmed_off_once()
-> Result<(), SourceError> {
    for outcome in &OUTCOMES {
        for fail_off in 0..=3 {
            let (_radio, device) = run_to(outcome, fail_off)?;
            let case = format!("{:?}, {fail_off} failed OFF", outcome.reason);
            let result = Session::new(device, None).finish(true, None, None);
            let text = result
                .as_ref()
                .map_or_else(ToString::to_string, |()| String::new());
            let named = outcome.cause.map_or(0, |cause| text.matches(cause).count());
            assert_eq!(
                named,
                usize::from(outcome.ends_by_itself()),
                "{case}: {text}"
            );
            assert_eq!(
                text.matches("panicked").count(),
                usize::from(outcome.panics()),
                "{case}: {text}"
            );
            // An unplugged receiver is off the bus. The report is about
            // that, and not about the OFF request that went nowhere.
            let unconfirmed = outcome.stop_leaves_off_unconfirmed(fail_off) && !outcome.unplugged();
            assert_eq!(
                text.matches("OFF unconfirmed").count(),
                usize::from(unconfirmed),
                "{case}: {text}"
            );
            // A failed first OFF request with a successful retry is not
            // reported to the user.
            assert!(!text.contains("first OFF failure"), "{case}: {text}");
            if outcome.unplugged() {
                assert!(
                    matches!(result, Err(SourceError::Disconnected { .. })),
                    "{case}: {text}"
                );
                continue;
            }
            match (outcome.ends_by_itself(), unconfirmed) {
                (false, false) => assert!(result.is_ok(), "{case}: {text}"),
                (true, false) => {
                    assert!(
                        matches!(result, Err(SourceError::RxTerminated(_))),
                        "{case}"
                    );
                }
                (_, true) => assert!(matches!(result, Err(SourceError::ReadFailed(_))), "{case}"),
            }
        }
    }
    Ok(())
}

/// What the user reads after a panic of the sample consumer. The stop of
/// the driver reports the panic, and that says nothing about receiver OFF.
#[test]
fn a_consumer_panic_is_a_receiver_failure_unless_receiver_off_stays_unconfirmed()
-> Result<(), SourceError> {
    const PANICKED: &str = "Airspy RX ended. sample consumer panicked";
    const OFF_FAILED: &str = "hardware fault or protocol violation";
    let panic = OUTCOMES.iter().find(|outcome| outcome.panics());
    let panic = panic.expect("an outcome with a panic");
    let at_stop = |fail_off| -> Result<String, SourceError> {
        let (_radio, device) = run_to(panic, fail_off)?;
        let result = Session::new(device, None).finish(true, None, None);
        Ok(result.expect_err("panicked").to_string())
    };
    // Receiver OFF is acknowledged: at once, or when it is asked again.
    for fail_off in 0..=2 {
        assert_eq!(at_stop(fail_off)?, PANICKED, "{fail_off} failed OFF");
    }
    assert_eq!(
        at_stop(3)?,
        format!(
            "read failed: {PANICKED}. Airspy RX shutdown failed (receiver OFF unconfirmed \
             ({OFF_FAILED}))"
        )
    );
    Ok(())
}

/// A stop that failed to confirm OFF can be repeated, and the repeat is the
/// answer. The report keeps the first failure.
#[test]
fn a_second_stop_confirms_receiver_off_after_the_first_one_failed() -> Result<(), SourceError> {
    let (_radio, mut device) = run_to(&OUTCOMES[0], 1)?;
    let (cause, cleanup) = diagnostics::join(&mut device, None, None);
    assert_eq!(cause, None);
    let failed = cleanup.expect_err("OFF refused").to_string();
    assert_eq!(failed.matches("OFF unconfirmed").count(), 1, "{failed}");
    assert!(device.end().off_error.is_some());
    let (cause, cleanup) = diagnostics::join(&mut device, None, None);
    assert_eq!((cause, cleanup), (None, Ok(())));
    Ok(())
}

/// The read reports the failure, the join after it is clean, and the next
/// run starts with an empty report.
#[test]
fn transfer_failure_survives_a_clean_join_and_a_restart_gets_a_fresh_report()
-> Result<(), SourceError> {
    const RATE: u32 = 2_500_000;
    for (error, detail) in [
        (TransferError::Disconnected, "disconnected"),
        (TransferError::Stall, "stalled"),
    ] {
        let radio = SimulatedRadio::r2();
        let mut device = radio.open();
        let mut stream = Stream::start(&mut device, RATE)?;
        let mut out = [Complex::default()];
        assert_eq!(stream.read_run(&device, &mut out, Duration::ZERO)?, 0);
        assert!(!stream.reported());
        radio.fail_stream(error);
        let failed = stream
            .read_run(&device, &mut out, WAIT)
            .expect_err("receive failure");
        assert!(
            match &failed {
                SourceError::Disconnected { cause } =>
                    error == TransferError::Disconnected && cause.contains(detail),
                SourceError::ReadFailed(why) =>
                    error != TransferError::Disconnected && why.contains(detail),
                _ => false,
            },
            "{failed}"
        );
        assert!(stream.reported());
        let (cause, cleanup) = diagnostics::join(&mut device, Some(stream.losses()), None);
        assert!(cause.expect("first stop cause").contains(detail));
        assert_eq!(cleanup, Ok(()));
        // The workers are joined, so the loss total of the run is known.
        assert_eq!(device.end().dropped_samples, Some(0));

        let mut fresh = Stream::start(&mut device, RATE)?;
        assert_eq!(device.end().reason, None);
        assert!(!fresh.reported());
        assert_eq!(fresh.read_run(&device, &mut out, Duration::ZERO)?, 0);
        Session::new(device, None).finish(true, None, None)?;
    }
    Ok(())
}
