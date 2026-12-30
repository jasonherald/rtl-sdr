//! RX termination describes the first failure. Only the result of `stop_rx`
//! can confirm receiver OFF, and worker diagnostics can arrive during join.

use super::{
    Counters, Halt,
    bias::BiasDevice,
    failure::{plain, unplugged},
};
use libairspy_rs::{Error, RxRetryCause, RxStopReason, RxTermination, TransferError};
use sdr_types::SourceError;
use std::sync::OnceLock;

#[derive(Clone, Default)]
pub(super) struct End {
    pub reason: Option<RxStopReason>,
    /// Why the adapter's own callback stopped the run, if it did. The
    /// driver does not know this. Whoever holds the run adds it.
    pub halt: Option<Halt>,
    pub worker_panicked: bool,
    pub off_error: Option<Error>,
    pub drain_timed_out: bool,
    pub dropped_samples: Option<u64>,
}

/// What a join could not confirm, in words for the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{report}")]
pub(super) struct Unconfirmed {
    pub report: String,
    /// The receiver is gone. That is the failure, and the rest follows
    /// from it.
    pub unplugged: bool,
}

impl From<Unconfirmed> for SourceError {
    fn from(failed: Unconfirmed) -> Self {
        let cause = failed.report;
        if failed.unplugged {
            Self::Disconnected { cause }
        } else {
            Self::ReadFailed(cause)
        }
    }
}

impl From<RxTermination> for End {
    fn from(end: RxTermination) -> Self {
        Self {
            reason: Some(end.reason),
            halt: None,
            worker_panicked: end.worker_panicked,
            off_error: end.receiver_off_error,
            drain_timed_out: end.drain_timed_out,
            dropped_samples: end.dropped_samples,
        }
    }
}

impl End {
    /// Why reception ended by itself, or `None` if it did not.
    pub fn cause(&self) -> Option<String> {
        let message = if self.ended_by_the_format() {
            "unexpected sample format".into()
        } else {
            match self.reason? {
                RxStopReason::Requested => return None,
                RxStopReason::Callback => "sample callback stopped".into(),
                RxStopReason::ConsumerPanicked => "sample consumer panicked".into(),
                RxStopReason::ReaderPanicked => "USB reader panicked".into(),
                RxStopReason::Transfer(error) => transfer(error),
                RxStopReason::RetryLimit(cause) => {
                    format!("USB retry limit reached ({})", retry(cause))
                }
                other => format!("{other:?}"),
            }
        };
        Some(format!("Airspy RX ended. {message}"))
    }

    /// Whether the driver ended the run because the receiver was unplugged.
    pub fn unplugged(&self) -> bool {
        self.reason == Some(RxStopReason::Transfer(TransferError::Disconnected))
    }

    /// The error for a run that ended with `why`. An unplugged receiver is
    /// the same error wherever it is found. `otherwise` is that of the
    /// request that found any other end.
    pub fn error(&self, why: String, otherwise: impl FnOnce(String) -> SourceError) -> SourceError {
        if self.unplugged() {
            SourceError::Disconnected { cause: why }
        } else {
            otherwise(why)
        }
    }

    /// Whether the adapter's own callback ended the run because of a
    /// sample format. The driver keeps the first reason that it records.
    /// It records the callback's stop once the callback has returned, and
    /// until then it has no reason. The owner's stop can come in between
    /// and be the one that it keeps. Neither is a failure, and the format
    /// is one. A failure that the driver recorded is the one to report.
    fn ended_by_the_format(&self) -> bool {
        use RxStopReason::{Callback, Requested};
        self.halt == Some(Halt::SampleFormat)
            && matches!(self.reason, None | Some(Callback | Requested))
    }

    /// What the owner's stop says about receiver OFF, or `None` if it does
    /// not say. After a worker panic the driver's stop reports the panic,
    /// whatever its own OFF request did. Receiver OFF is then acknowledged
    /// if no OFF request of this run failed. If one did, a later one may
    /// still have worked, and only another request can tell.
    fn receiver_off(&self, stop: Result<(), Error>) -> Option<Result<(), Error>> {
        match stop {
            Err(Error::StreamingThread) if self.off_error.is_some() => None,
            Err(Error::StreamingThread) => Some(Ok(())),
            off => Some(off),
        }
    }

    /// Report independent failures discovered during teardown. `off` is
    /// the result of the last receiver-OFF request.
    fn cleanup(&self, off: Result<(), Error>) -> Result<(), Unconfirmed> {
        let unplugged = off.as_ref().is_err_and(unplugged);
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
        if let Err(error) = off {
            // The report says why in plain words. The errors as the
            // driver made them go to the log.
            tracing::warn!(?error, first = ?self.off_error, "Airspy receiver OFF unconfirmed");
            issues.push(format!("receiver OFF unconfirmed ({})", plain(&error)));
            if let Some(first) = &self.off_error
                && !same_failure(first, &error)
            {
                issues.push(format!("first OFF failure ({})", plain(first)));
            }
        } else if let Some(first) = &self.off_error {
            // A successful owner retry confirms OFF even though the first
            // automatic OFF error remains in the driver report.
            tracing::warn!(%first, "Airspy receiver OFF succeeded on retry");
        }
        if issues.is_empty() {
            Ok(())
        } else {
            Err(Unconfirmed {
                report: issues.join(". "),
                unplugged,
            })
        }
    }
}

/// Whether the owner's receiver-OFF request failed in the same way as the
/// one that the driver had sent itself. The report then names the failure
/// once. An OFF request fails with a USB transfer error or with a length
/// that does not match, and two of those are the same only if they say
/// the same. Any other two errors are the same if they are the same
/// variant.
fn same_failure(first: &Error, second: &Error) -> bool {
    match (first, second) {
        (Error::Transfer(first), Error::Transfer(second)) => first == second,
        (
            Error::TransferLengthMismatch {
                expected: wanted,
                actual: got,
            },
            Error::TransferLengthMismatch { expected, actual },
        ) => (wanted, got) == (expected, actual),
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
/// `halt` is where the callback of the run records why it stopped it. The
/// callback can still run until the join, so the record is read after it.
pub(super) fn join(
    device: &mut impl BiasDevice,
    losses: Option<&Counters>,
    halt: Option<&OnceLock<Halt>>,
) -> (Option<String>, Result<(), Unconfirmed>) {
    let stop = device.stop();
    let end = device.end();
    let end = End {
        halt: halt.and_then(OnceLock::get).copied(),
        ..end
    };
    if let Some(losses) = losses {
        losses.joined(end.dropped_samples);
    }
    // The workers are joined, so another stop is a plain receiver-OFF
    // request, and its result is definite.
    let off = end.receiver_off(stop).unwrap_or_else(|| device.stop());
    (end.cause(), end.cleanup(off))
}

/// Never overwrite the final report with the next start on a retune.
pub(super) fn pause(
    device: &mut impl BiasDevice,
    losses: &Counters,
    halt: Option<&OnceLock<Halt>>,
) -> Result<(), Unconfirmed> {
    let (cause, cleanup) = join(device, Some(losses), halt);
    let Some(cause) = cause else {
        return cleanup;
    };
    let ended = device.end().unplugged();
    Err(match cleanup {
        Ok(()) => Unconfirmed {
            report: cause,
            unplugged: ended,
        },
        Err(cleanup) => Unconfirmed {
            report: format!("{cause}. {cleanup}"),
            unplugged: ended || cleanup.unplugged,
        },
    })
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

    /// The driver's `Callback` says only that a callback stopped the run.
    /// The reason of the run's own callback takes its place, also before
    /// the driver has recorded anything, and when the owner's stop was
    /// recorded first. It takes the place of no failure of the driver.
    #[test]
    fn airspy_format_halt_is_named_unless_the_driver_recorded_a_failure() {
        use RxStopReason::{Callback, Requested, Transfer};
        let cause = |reason, halt| {
            End {
                reason,
                halt,
                ..Default::default()
            }
            .cause()
        };
        let format = Some("Airspy RX ended. unexpected sample format".to_owned());
        assert_eq!(cause(Some(Callback), Some(Halt::SampleFormat)), format);
        assert_eq!(cause(None, Some(Halt::SampleFormat)), format);
        // Nobody reads once the reader has gone. The driver's words stand.
        assert_eq!(
            cause(Some(Callback), Some(Halt::ReaderGone)).as_deref(),
            Some("Airspy RX ended. sample callback stopped")
        );
        assert_eq!(cause(None, Some(Halt::ReaderGone)), None);
        // The first failure is the one to report.
        let stalled = cause(
            Some(Transfer(TransferError::Stall)),
            Some(Halt::SampleFormat),
        )
        .expect("RX failed");
        assert!(stalled.contains("stalled"), "{stalled}");
        // The owner's stop is quiet, and hides no wrong format: it can be
        // recorded while the callback that found one has yet to return.
        assert_eq!(cause(Some(Requested), None), None);
        assert_eq!(cause(Some(Requested), Some(Halt::ReaderGone)), None);
        assert_eq!(cause(Some(Requested), Some(Halt::SampleFormat)), format);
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
            assert_eq!(error.report.matches(detail).count(), 1);
        }
        let recovered = End {
            off_error: Some(TransferError::Fault.into()),
            ..Default::default()
        };
        assert!(recovered.cause().is_none());
        recovered.cleanup(Ok(())).expect("clean teardown");
    }

    #[test]
    fn airspy_primary_worker_panic_is_the_cause_and_not_a_cleanup_error() {
        for reason in [RxStopReason::ReaderPanicked, RxStopReason::ConsumerPanicked] {
            let end = End {
                reason: Some(reason),
                worker_panicked: true,
                ..Default::default()
            };
            assert!(end.cause().expect("RX failed").contains("panicked"));
            // After a worker panic the driver's stop never returns `Ok`.
            let off = end.receiver_off(Err(Error::StreamingThread));
            assert!(matches!(off, Some(Ok(()))), "{off:?}");
            assert_eq!(end.cleanup(Ok(())), Ok(()));
        }
    }

    /// Only the report of a panic leaves receiver OFF open, and only if an
    /// OFF request of the run failed. Every other result of the stop is
    /// the result of its own OFF request.
    #[test]
    fn airspy_stop_that_reports_a_panic_says_nothing_about_receiver_off() {
        let panicked = End {
            reason: Some(RxStopReason::ConsumerPanicked),
            worker_panicked: true,
            off_error: Some(TransferError::Fault.into()),
            ..Default::default()
        };
        assert!(panicked.receiver_off(Err(Error::StreamingThread)).is_none());
        let off = panicked.receiver_off(Ok(()));
        assert!(matches!(off, Some(Ok(()))), "{off:?}");
        // The lock of the OFF request was poisoned, and OFF was not sent.
        let off = panicked.receiver_off(Err(Error::Thread));
        assert!(matches!(off, Some(Err(Error::Thread))), "{off:?}");
        let off = End::default().receiver_off(Err(TransferError::Stall.into()));
        assert!(
            matches!(off, Some(Err(Error::Transfer(TransferError::Stall)))),
            "{off:?}"
        );
    }

    /// The report has both causes in plain words. The errors as the
    /// driver made them are in the log.
    #[test]
    fn an_unconfirmed_receiver_off_keeps_both_errors_in_the_log() {
        let end = End {
            off_error: Some(TransferError::Stall.into()),
            ..End::default()
        };
        let (report, lines) =
            crate::tests::logged::logged(|| end.cleanup(Err(TransferError::Fault.into())));
        assert_eq!(
            report,
            Err(Unconfirmed {
                report: "receiver OFF unconfirmed (hardware fault or protocol violation). first \
                         OFF failure (endpoint stalled)"
                    .to_owned(),
                unplugged: false,
            })
        );
        assert_eq!(
            lines,
            [
                "WARN message=Airspy receiver OFF unconfirmed error=Transfer(Fault) \
              first=Some(Transfer(Stall))"
            ]
        );
    }

    /// The driver's own OFF request can fail with a transfer error, or
    /// with a length that does not match. The owner's stop can also report
    /// a worker panic instead.
    #[test]
    fn airspy_off_failures_are_the_same_only_if_they_say_the_same() {
        let stall = || Error::from(TransferError::Stall);
        let fault = || Error::from(TransferError::Fault);
        let length = |expected, actual| Error::TransferLengthMismatch { expected, actual };
        assert!(same_failure(&stall(), &stall()));
        assert!(!same_failure(&stall(), &fault()));
        assert!(!same_failure(&stall(), &Error::StreamingThread));
        assert!(!same_failure(&length(0, 1), &fault()));
        // Two lengths that do not match are the same only if both the
        // length asked for and the length reported are.
        assert!(same_failure(&length(0, 1), &length(0, 1)));
        assert!(!same_failure(&length(0, 1), &length(0, 2)));
        assert!(!same_failure(&length(0, 1), &length(1, 1)));
        // Errors that hold nothing are the same by variant.
        assert!(same_failure(&Error::Busy, &Error::Busy));
        assert!(!same_failure(&Error::Busy, &Error::StreamingThread));
    }
}
