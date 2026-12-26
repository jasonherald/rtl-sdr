//! RX termination describes the first failure. Only the result of `stop_rx`
//! can confirm receiver OFF, and worker diagnostics can arrive during join.

use super::bias::BiasDevice;
use libairspy_rs::{RxRetryCause, RxStopReason, RxTermination, TransferError};

#[derive(Clone, Default)]
pub(super) struct End {
    pub reason: Option<RxStopReason>,
    pub worker_panicked: bool,
    pub off_error: Option<String>,
    pub drain_timed_out: bool,
}

impl From<RxTermination> for End {
    fn from(end: RxTermination) -> Self {
        Self {
            reason: Some(end.reason),
            worker_panicked: end.worker_panicked,
            off_error: end.receiver_off_error.map(|e| e.to_string()),
            drain_timed_out: end.drain_timed_out,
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
    fn cleanup(&self, stop: Result<(), String>) -> Result<(), String> {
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
                && first != &error
            {
                issues.push(format!("first OFF failure ({first})"));
            }
        } else if let Some(first) = &self.off_error {
            // A successful owner retry confirms OFF even though the first
            // automatic OFF error remains in the driver report.
            tracing::warn!(first, "Airspy receiver OFF succeeded on retry");
        }
        if issues.is_empty() {
            Ok(())
        } else {
            Err(issues.join(". "))
        }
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
pub(super) fn join(device: &mut impl BiasDevice) -> (Option<String>, Result<(), String>) {
    let stop = device.stop();
    let end = device.end();
    (end.cause(), end.cleanup(stop))
}

/// Never overwrite the final report with the next start on a retune.
pub(super) fn pause(device: &mut impl BiasDevice) -> Result<(), String> {
    match join(device) {
        (Some(cause), Err(cleanup)) => Err(format!("{cause}. {cleanup}")),
        (Some(cause), Ok(())) => Err(cause),
        (None, result) => result,
    }
}
