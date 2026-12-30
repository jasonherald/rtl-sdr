//! RX termination describes the first failure. Only the result of `stop_rx`
//! can confirm receiver OFF, and worker diagnostics can arrive during join.

use super::{Counters, bias::BiasDevice};
use libairspy_rs::{Error, RxRetryCause, RxStopReason, RxTermination, TransferError};

#[derive(Clone, Default)]
pub(super) struct End {
    pub reason: Option<RxStopReason>,
    pub worker_panicked: bool,
    pub off_error: Option<Error>,
    pub drain_timed_out: bool,
    pub dropped_samples: Option<u64>,
}

impl From<RxTermination> for End {
    fn from(end: RxTermination) -> Self {
        Self {
            reason: Some(end.reason),
            worker_panicked: end.worker_panicked,
            off_error: end.receiver_off_error,
            drain_timed_out: end.drain_timed_out,
            dropped_samples: end.dropped_samples,
        }
    }
}

impl End {
    pub fn cause(&self) -> Option<String> {
        let message = match self.reason? {
            RxStopReason::Requested => return None,
            RxStopReason::Callback => "sample callback stopped".into(),
            RxStopReason::ConsumerPanicked => "sample consumer panicked".into(),
            RxStopReason::ReaderPanicked => "USB reader panicked".into(),
            RxStopReason::Transfer(error) => transfer(error),
            RxStopReason::RetryLimit(cause) => {
                format!("USB retry limit reached ({})", retry(cause))
            }
            other => format!("{other:?}"),
        };
        Some(format!("Airspy RX ended. {message}"))
    }

    /// Report independent failures discovered during teardown.
    fn cleanup(&self, stop: Result<(), Error>) -> Result<(), String> {
        let mut issues = Vec::new();
        if self.worker_panicked
            && !matches!(
                self.reason,
                Some(RxStopReason::ReaderPanicked | RxStopReason::ConsumerPanicked)
            )
        {
            issues.push("RX worker panicked".to_owned());
        }
        if self.drain_timed_out {
            issues.push("USB cancellation timed out".into());
        }
        if let Err(error) = stop {
            issues.push(format!("receiver OFF unconfirmed ({error})"));
            if let Some(first) = &self.off_error
                && !same_failure(first, &error)
            {
                issues.push(format!("first OFF failure ({first})"));
            }
        } else if let Some(first) = &self.off_error {
            // A successful owner retry confirms OFF even though the first
            // automatic OFF error remains in the driver report.
            tracing::warn!(%first, "Airspy receiver OFF succeeded on retry");
        }
        if issues.is_empty() {
            Ok(())
        } else {
            Err(issues.join(". "))
        }
    }
}

/// Whether the owner's receiver-OFF request failed in the same way as the
/// one that the driver had sent itself. The report then names the failure
/// once. Two USB transfer errors are the same if the transfer failed in
/// the same way, and any other two errors if they are the same variant.
fn same_failure(first: &Error, second: &Error) -> bool {
    match (first, second) {
        (Error::Transfer(first), Error::Transfer(second)) => first == second,
        _ => std::mem::discriminant(first) == std::mem::discriminant(second),
    }
}

fn transfer(error: TransferError) -> String {
    match error {
        TransferError::Disconnected => "USB device disconnected. Reconnect the Airspy".into(),
        TransferError::Stall => "USB endpoint stalled. Restart playback".into(),
        other => format!("USB transfer failed ({other})"),
    }
}

fn retry(cause: RxRetryCause) -> String {
    match cause {
        RxRetryCause::Timeout => "transfer timed out".into(),
        RxRetryCause::ShortTransfer { expected, actual } => {
            format!("received {actual} of {expected} bytes")
        }
        RxRetryCause::Transfer(error) => transfer(error),
        other => format!("{other:?}"),
    }
}

/// Keep the two outcomes separate. A clean join can follow a failed transfer.
pub(super) fn join(
    device: &mut impl BiasDevice,
    losses: Option<&Counters>,
) -> (Option<String>, Result<(), String>) {
    let stop = device.stop();
    let end = device.end();
    if let Some(losses) = losses {
        losses.joined(end.dropped_samples);
    }
    (end.cause(), end.cleanup(stop))
}

/// Never overwrite the final report with the next start on a retune.
pub(super) fn pause(device: &mut impl BiasDevice, losses: &Counters) -> Result<(), String> {
    match join(device, Some(losses)) {
        (Some(cause), Err(cleanup)) => Err(format!("{cause}. {cleanup}")),
        (Some(cause), Ok(())) => Err(cause),
        (None, result) => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn airspy_reasons_preserve_callback_transfer_and_retry_details() {
        use RxStopReason::{Callback, RetryLimit, Transfer};
        for (reason, detail) in [
            (Callback, "callback stopped"),
            (Transfer(TransferError::Fault), "USB transfer failed"),
            (RetryLimit(RxRetryCause::Timeout), "timed out"),
            (
                RetryLimit(RxRetryCause::ShortTransfer {
                    expected: 4096,
                    actual: 17,
                }),
                "17 of 4096 bytes",
            ),
            (
                RetryLimit(RxRetryCause::Transfer(TransferError::Stall)),
                "stalled",
            ),
        ] {
            let end = End {
                reason: Some(reason),
                ..Default::default()
            };
            let message = end.cause().expect("RX failed");
            assert_eq!(message.matches(detail).count(), 1);
            assert_eq!(
                message.contains("retry limit"),
                matches!(reason, RetryLimit(_))
            );
            end.cleanup(Ok(())).expect("clean teardown");
        }
    }

    #[test]
    fn airspy_requested_stop_is_quiet_but_independent_cleanup_failures_survive() {
        let end = End {
            reason: Some(RxStopReason::Requested),
            worker_panicked: true,
            drain_timed_out: true,
            off_error: Some(TransferError::Fault.into()),
            ..Default::default()
        };
        assert!(end.cause().is_none());
        let error = end
            .cleanup(Err(TransferError::Fault.into()))
            .expect_err("OFF failed");
        for detail in [
            "worker panicked",
            "cancellation timed out",
            "hardware fault",
        ] {
            assert_eq!(error.matches(detail).count(), 1);
        }
        let recovered = End {
            off_error: Some(TransferError::Fault.into()),
            ..Default::default()
        };
        assert!(recovered.cause().is_none());
        recovered.cleanup(Ok(())).expect("clean teardown");
    }

    #[test]
    fn airspy_primary_worker_panic_is_not_repeated_as_a_cleanup_error() {
        // After a worker panic the driver's stop never returns `Ok`.
        let stop = Error::StreamingThread.to_string();
        for reason in [RxStopReason::ReaderPanicked, RxStopReason::ConsumerPanicked] {
            let end = End {
                reason: Some(reason),
                worker_panicked: true,
                ..Default::default()
            };
            assert!(end.cause().expect("RX failed").contains("panicked"));
            let error = end
                .cleanup(Err(Error::StreamingThread))
                .expect_err("panic reported");
            assert!(!error.contains("panicked"), "{error}");
            assert_eq!(error.matches(&stop).count(), 1, "{error}");
        }
    }

    /// The driver's own OFF request can fail with a transfer error, or
    /// with a length that does not match. The owner's stop can also report
    /// a worker panic instead.
    #[test]
    fn airspy_off_failures_are_the_same_by_variant_and_by_transfer_error() {
        let stall = || Error::from(TransferError::Stall);
        let fault = || Error::from(TransferError::Fault);
        let length = |actual| Error::TransferLengthMismatch {
            expected: 0,
            actual,
        };
        assert!(same_failure(&stall(), &stall()));
        assert!(!same_failure(&stall(), &fault()));
        assert!(!same_failure(&stall(), &Error::StreamingThread));
        assert!(!same_failure(&length(1), &fault()));
        // The variant decides, not what it holds.
        assert!(same_failure(&length(1), &length(2)));
    }
}
