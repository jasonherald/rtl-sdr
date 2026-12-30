//! What a failed control request says about the receiver.

use super::SourceError;
use librtlsdr_rs::{RtlSdrError, TunerError};
use sdr_types::GainState;

/// The gain requests that carry no value, as a failed one names them.
pub(super) const GAIN_MODE: &str = "gain mode";
pub(super) const DIGITAL_AGC: &str = "RTL AGC";
/// Tenths of a dB in a dB, for user-facing gain text.
const TENTHS_PER_DB: f64 = 10.0;
/// Samples per second per Msps, for user-facing rate text.
const SPS_PER_MSPS: f64 = 1_000_000.0;

/// Whether a control request failed because the receiver is unplugged. Only
/// the errors that say so count. `RtlSdrError::is_disconnected` also takes
/// a stall for one, which is how a connected dongle refuses a request.
pub(super) fn says_unplugged(error: &RtlSdrError) -> bool {
    matches!(
        error,
        RtlSdrError::DeviceLost | RtlSdrError::Usb(rusb::Error::NoDevice)
    )
}

/// A lost connection, or what `refused` makes of the driver's reason from
/// a receiver that is still there.
pub(super) fn failed(
    error: &RtlSdrError,
    refused: impl FnOnce(String) -> SourceError,
) -> SourceError {
    let cause = invalid_value(error).unwrap_or_else(|| error.to_string());
    if says_unplugged(error) {
        SourceError::Disconnected { cause }
    } else {
        refused(cause)
    }
}

/// Why the driver refused the value of a request, or `None` if the device
/// failed to take one that is valid.
fn invalid_value(error: &RtlSdrError) -> Option<String> {
    match error {
        RtlSdrError::InvalidParameter(why) => Some(why.clone()),
        RtlSdrError::InvalidSampleRate { .. }
        | RtlSdrError::Tuner(TunerError::InvalidGain { .. }) => Some(error.to_string()),
        _ => None,
    }
}

/// The error of a `request` for a valid or an invalid value. `on_device`
/// makes the error of a device that failed to take it.
fn write_failed(
    request: &str,
    error: &RtlSdrError,
    on_device: impl FnOnce(String) -> SourceError,
) -> SourceError {
    match invalid_value(error) {
        Some(why) => SourceError::InvalidParameter(why),
        None => failed(error, |cause| on_device(format!("{request}: {cause}"))),
    }
}

/// The dongle did not take a sample rate.
pub(super) fn rate_failed(rate_hz: f64, error: &RtlSdrError) -> SourceError {
    let request = format!("{} Msps", rate_hz / SPS_PER_MSPS);
    write_failed(&request, error, |cause| SourceError::SampleRate { cause })
}

/// The dongle did not take a gain request. It is several writes and this
/// source undoes none of them, so the gain is unknown.
pub(super) fn gain_failed(request: &str, error: &RtlSdrError) -> SourceError {
    write_failed(request, error, |cause| SourceError::Gain {
        state: GainState::Unknown,
        cause,
    })
}

/// [`gain_failed`] for a gain of the tuner, in tenths of a dB.
pub(super) fn tuner_gain_failed(tenths: i32, error: &RtlSdrError) -> SourceError {
    let request = format!("{:.1} dB", f64::from(tenths) / TENTHS_PER_DB);
    gain_failed(&request, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE_HZ: f64 = 1_024_000.0;
    const GAIN_TENTHS: i32 = 297;

    /// What the source makes of each write of a rate or a gain that fails
    /// with `error`.
    fn writes(error: &RtlSdrError) -> [SourceError; 4] {
        [
            rate_failed(RATE_HZ, error),
            tuner_gain_failed(GAIN_TENTHS, error),
            gain_failed(GAIN_MODE, error),
            gain_failed(DIGITAL_AGC, error),
        ]
    }

    /// The gain is several writes, and none of them is undone, so nobody
    /// knows which gain is in force.
    #[test]
    fn a_write_that_fails_on_the_device_is_no_invalid_parameter() {
        for error in [
            RtlSdrError::Usb(rusb::Error::Pipe),
            RtlSdrError::Usb(rusb::Error::Timeout),
            RtlSdrError::Tuner(TunerError::ShadowCacheMiss { reg: 5 }),
        ] {
            let [rate, gains @ ..] = writes(&error);
            assert!(matches!(rate, SourceError::SampleRate { .. }), "{rate:?}");
            assert_eq!(
                rate.to_string(),
                format!("sample rate change failed: 1.024 Msps: {error}")
            );
            for (gain, request) in gains.iter().zip(["29.7 dB", "gain mode", "RTL AGC"]) {
                assert!(
                    matches!(
                        gain,
                        SourceError::Gain {
                            state: GainState::Unknown,
                            ..
                        }
                    ),
                    "{gain:?}"
                );
                assert_eq!(
                    gain.to_string(),
                    format!("gain change failed: {request}: {error}")
                );
            }
        }
    }

    #[test]
    fn a_value_that_the_driver_refuses_is_an_invalid_parameter() {
        for (error, text) in [
            (
                RtlSdrError::InvalidParameter("tune higher first".into()),
                "invalid parameter: tune higher first",
            ),
            (
                RtlSdrError::InvalidSampleRate { rate_hz: 500_000 },
                "invalid parameter: invalid sample rate: 500000 Hz",
            ),
            (
                RtlSdrError::Tuner(TunerError::InvalidGain {
                    what: "E4K mixer gain",
                    detail: "7".into(),
                }),
                "invalid parameter: tuner error: invalid gain (E4K mixer gain): 7",
            ),
        ] {
            for refused in writes(&error) {
                assert!(matches!(refused, SourceError::InvalidParameter(_)));
                assert_eq!(refused.to_string(), text);
            }
        }
    }

    #[test]
    fn a_write_to_an_unplugged_receiver_is_a_lost_connection() {
        for lost in writes(&RtlSdrError::DeviceLost) {
            assert!(
                matches!(&lost, SourceError::Disconnected { cause }
                    if cause.ends_with("device lost")),
                "{lost:?}"
            );
        }
    }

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
        ] {
            assert!(matches!(
                failed(&error, SourceError::TuneFailed),
                SourceError::TuneFailed(cause) if cause == error.to_string()
            ));
        }
    }

    /// The driver's answer to offset tuning on an R820T.
    #[test]
    fn a_refused_value_is_given_without_the_drivers_lead_in() {
        const WHY: &str = "offset tuning not supported for R82XX tuners";
        let refused = failed(
            &RtlSdrError::InvalidParameter(WHY.into()),
            SourceError::TuneFailed,
        );
        assert_eq!(refused.to_string(), format!("tune failed: {WHY}"));
    }
}
