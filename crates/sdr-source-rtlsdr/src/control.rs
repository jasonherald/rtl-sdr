//! What a failed control request says about the receiver.

use super::SourceError;
use librtlsdr_rs::RtlSdrError;

/// Whether a control request failed because the receiver is unplugged. Only
/// the errors that say so count. `RtlSdrError::is_disconnected` also takes
/// a stall for one, which is how a connected dongle refuses a request.
pub(super) fn says_unplugged(error: &RtlSdrError) -> bool {
    matches!(
        error,
        RtlSdrError::DeviceLost | RtlSdrError::Usb(rusb::Error::NoDevice)
    )
}

/// A lost connection, or what `refused` makes of the driver's text from a
/// receiver that is still there.
pub(super) fn failed(
    error: &RtlSdrError,
    refused: impl FnOnce(String) -> SourceError,
) -> SourceError {
    let cause = error.to_string();
    if says_unplugged(error) {
        SourceError::Disconnected { cause }
    } else {
        refused(cause)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unplugged_receiver_is_a_lost_connection() {
        for error in [
            RtlSdrError::DeviceLost,
            RtlSdrError::Usb(rusb::Error::NoDevice),
        ] {
            assert!(matches!(
                failed(&error, SourceError::TuneFailed),
                SourceError::Disconnected { cause } if cause == error.to_string()
            ));
        }
        for error in [
            RtlSdrError::Usb(rusb::Error::Pipe),
            RtlSdrError::Usb(rusb::Error::Io),
            RtlSdrError::InvalidParameter("PLL".into()),
        ] {
            assert!(matches!(
                failed(&error, SourceError::TuneFailed),
                SourceError::TuneFailed(cause) if cause == error.to_string()
            ));
        }
    }
}
