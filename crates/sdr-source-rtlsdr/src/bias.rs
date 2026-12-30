//! Bind antenna power to an identifiable USB handle, never to index zero.

use super::{RtlSdrDevice, SourceError, control::says_unplugged};
use librtlsdr_rs::RtlSdrError;
use sdr_types::PowerState;

/// A bias-T request that reached no acknowledged state. This receiver
/// sends no recovery OFF, and its GPIO can stay latched after release, so
/// antenna power is unknown whatever failed.
fn unconfirmed(cause: impl std::fmt::Display) -> SourceError {
    SourceError::AntennaPower {
        state: PowerState::Unknown,
        cause: cause.to_string(),
    }
}

/// The receiver did not acknowledge a bias-T request.
pub(super) fn write_failed(error: &RtlSdrError) -> SourceError {
    let cause = format!("RTL-SDR bias-T request failed ({error})");
    if says_unplugged(error) {
        SourceError::Disconnected { cause }
    } else {
        unconfirmed(cause)
    }
}

/// The receiver could not be opened for a bias-T edit while idle.
fn open_failed(error: impl std::fmt::Display) -> SourceError {
    unconfirmed(format!(
        "RTL-SDR could not be opened to change bias-T ({error})"
    ))
}

fn unique_at(serials: &[String], index: u32) -> Option<&str> {
    let target = serials.get(index as usize)?.as_str();
    // An unreadable descriptor could hide another match.
    if serials.iter().any(|sn| sn.trim().is_empty())
        || serials.iter().filter(|sn| sn.as_str() == target).count() != 1
    {
        return None;
    }
    Some(target)
}

/// Snapshot the identity for the idle UI. This reads descriptors only.
#[must_use]
pub fn idle_bias_target(index: u32) -> Option<String> {
    let serials: Vec<_> = librtlsdr_rs::list_devices()
        .into_iter()
        .map(|d| d.serial)
        .collect();
    unique_at(&serials, index).map(str::to_owned)
}

pub(super) fn verified_serial<'a>(opened: &'a str, target: Option<&str>) -> Option<&'a str> {
    (!opened.trim().is_empty() && Some(opened) == target).then_some(opened)
}

trait BiasDevice {
    fn serial(&self) -> &str;
    fn write(&self, enabled: bool) -> Result<(), SourceError>;
}

impl BiasDevice for RtlSdrDevice {
    fn serial(&self) -> &str {
        RtlSdrDevice::serial(self)
    }

    fn write(&self, enabled: bool) -> Result<(), SourceError> {
        self.set_bias_tee(enabled)
            .map_err(|error| write_failed(&error))
    }
}

fn checked_write<D: BiasDevice>(
    expected: &str,
    enabled: bool,
    scan: impl Fn() -> Option<String>,
    open: impl FnOnce() -> Result<D, SourceError>,
) -> Result<(), SourceError> {
    let changed = || {
        unconfirmed(
            "RTL-SDR changed or its serial is ambiguous. Start playback to check the receiver.",
        )
    };
    verified_serial(expected, scan().as_deref()).ok_or_else(changed)?;
    let device = open()?;
    // A replacement can arrive between enumeration and claim. Verify the
    // exact handle that will receive the GPIO command and repeat the scan.
    if device.serial() != expected || verified_serial(expected, scan().as_deref()).is_none() {
        return Err(changed());
    }
    device.write(enabled)
}

/// Briefly open the acknowledged receiver for a paused bias-T edit (#652).
/// The GPIO can stay latched after release. Reject a missing, replaced or
/// ambiguous target before any power request.
pub fn apply_bias_tee_idle(index: u32, expected: &str, enabled: bool) -> Result<(), SourceError> {
    checked_write(
        expected,
        enabled,
        || idle_bias_target(index),
        || RtlSdrDevice::open(index).map_err(open_failed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Mock<'a>(&'a str, &'a Cell<Option<bool>>);

    impl BiasDevice for Mock<'_> {
        fn serial(&self) -> &str {
            self.0
        }
        fn write(&self, enabled: bool) -> Result<(), SourceError> {
            self.1.set(Some(enabled));
            Ok(())
        }
    }

    #[test]
    fn replay_requires_a_unique_serial_on_the_open_handle() {
        let serials = ["A".to_owned(), "B".to_owned()];
        assert_eq!(verified_serial("A", unique_at(&serials, 0)), Some("A"));
        assert_eq!(verified_serial("B", unique_at(&serials, 0)), None);
        assert_eq!(verified_serial("", Some("")), None);
        for other in ["A", "", " "] {
            assert_eq!(unique_at(&["A".into(), other.into()], 0), None);
        }
        assert_eq!(unique_at(&[], 0), None);
    }

    fn power_after(error: &SourceError) -> Option<PowerState> {
        match error {
            SourceError::AntennaPower { state, .. } => Some(*state),
            _ => None,
        }
    }

    /// A bias-T failure is no failed tune, and this receiver never knows
    /// that power is off after one: it sends no recovery OFF, and the
    /// GPIO can stay latched.
    #[test]
    fn a_failed_bias_request_leaves_antenna_power_unknown() {
        let error = write_failed(&RtlSdrError::Usb(rusb::Error::Pipe));
        // A stall is how a dongle refuses a request. It is still there.
        assert_eq!(power_after(&error), Some(PowerState::Unknown));
        // The text names the receiver and the request, not a driver call.
        assert_eq!(
            error.to_string(),
            "RTL-SDR bias-T request failed (USB error: Pipe error)"
        );
    }

    #[test]
    fn a_bias_request_to_an_unplugged_dongle_is_a_lost_connection() {
        for gone in [
            RtlSdrError::DeviceLost,
            RtlSdrError::Usb(rusb::Error::NoDevice),
        ] {
            let error = write_failed(&gone);
            assert!(
                matches!(&error, SourceError::Disconnected { cause }
                    if cause.starts_with("RTL-SDR bias-T request failed (")),
                "{error}"
            );
        }
    }

    /// A receiver that cannot be opened for the idle edit gets no request.
    /// The error of the open is the error of the edit.
    #[test]
    fn a_failed_open_for_the_idle_edit_is_reported_as_it_is() {
        let result = checked_write(
            "A",
            false,
            || Some("A".to_owned()),
            || Err::<Mock<'_>, _>(open_failed("LIBUSB_ERROR_BUSY")),
        );
        let error = result.expect_err("the open failed");
        assert_eq!(power_after(&error), Some(PowerState::Unknown));
        assert_eq!(
            error.to_string(),
            "RTL-SDR could not be opened to change bias-T (LIBUSB_ERROR_BUSY)"
        );
    }

    #[test]
    fn idle_write_checks_the_same_handle_and_both_scans() {
        for (before, opened, after, allowed) in [
            ("A", "A", "A", true),
            ("A", "B", "A", false),
            ("B", "B", "B", false),
            ("A", "", "A", false),
            ("A", "A", "", false),
            ("A", "A", "B", false),
        ] {
            let write = Cell::new(None);
            let claimed = Cell::new(false);
            let result = checked_write(
                "A",
                true,
                || Some(if claimed.get() { after } else { before }.to_owned()),
                || {
                    claimed.set(true);
                    Ok(Mock(opened, &write))
                },
            );
            assert_eq!(result.is_ok(), allowed);
            assert_eq!(write.get(), allowed.then_some(true));
            if let Err(error) = result {
                // Nothing was sent, but the GPIO of the receiver that was
                // there before can still be latched.
                assert_eq!(power_after(&error), Some(PowerState::Unknown), "{error}");
                assert!(error.to_string().starts_with("RTL-SDR changed"), "{error}");
            }
            if before == "B" {
                assert!(!claimed.get());
            }
        }
    }
}
