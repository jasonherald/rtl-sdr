//! Bind antenna power to an identifiable USB handle, never to index zero.

use super::{RtlSdrDevice, SourceError};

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
            .map_err(|e| SourceError::TuneFailed(format!("set_bias_tee: {e}")))
    }
}

fn checked_write<D: BiasDevice>(
    expected: &str,
    enabled: bool,
    scan: impl Fn() -> Option<String>,
    open: impl FnOnce() -> Result<D, SourceError>,
) -> Result<(), SourceError> {
    let changed = || {
        SourceError::TuneFailed(
            "RTL-SDR changed or its serial is ambiguous. Start playback to check the receiver."
                .into(),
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
        || {
            RtlSdrDevice::open(index)
                .map_err(|e| SourceError::TuneFailed(format!("open for bias-T: {e}")))
        },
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
            if before == "B" {
                assert!(!claimed.get());
            }
        }
    }
}
