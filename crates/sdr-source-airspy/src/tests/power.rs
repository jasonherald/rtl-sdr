//! The antenna-power session on a mock device: the order of its
//! requests, and what a failed request leaves to clean up.

use super::bias::{BiasDevice, Session};
use super::unit;
use libairspy_rs::{Error, TransferError};
use std::cell::{Cell, RefCell};
use std::num::NonZeroU64;

/// What the user reads for the failure that the mock gives each
/// request: bias-T ON stalls, bias-T OFF faults, and the stop finds the
/// receiver unplugged. A stall reads as the driver's message, and an
/// unplugged receiver in the adapter's own words.
const ON_FAILED: &str = "endpoint stalled";
const STOP_FAILED: &str = "The Airspy was unplugged";

#[derive(Default)]
struct Mock {
    calls: RefCell<Vec<&'static str>>,
    fail_on: bool,
    off_failures: Cell<usize>,
    fail_rx: bool,
}

impl BiasDevice for &Mock {
    fn streaming(&self) -> bool {
        true
    }
    fn bias(&self, enabled: bool) -> Result<(), Error> {
        self.calls
            .borrow_mut()
            .push(if enabled { "ON" } else { "OFF" });
        if enabled && self.fail_on {
            return Err(TransferError::Stall.into());
        }
        if !enabled && self.off_failures.get() > 0 {
            self.off_failures.set(self.off_failures.get() - 1);
            return Err(TransferError::Fault.into());
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Error> {
        self.calls.borrow_mut().push("stop");
        if self.fail_rx {
            return Err(TransferError::Disconnected.into());
        }
        Ok(())
    }
}

#[test]
fn stop_retries_bias_off_before_stopping_rx() {
    let mock = Mock::default();
    let mut session = Session::new(&mock, None);
    session.set_bias(false).expect("start unpowered");
    session.set_bias(true).expect("live ON");
    mock.off_failures.set(1);
    session.shutdown().expect("OFF retry succeeded");
    assert_eq!(*mock.calls.borrow(), ["OFF", "ON", "OFF", "OFF", "stop"]);
}

#[test]
fn drop_after_successful_or_failed_enable_covers_early_returns() {
    for fail_on in [false, true] {
        let mock = Mock {
            fail_on,
            ..Mock::default()
        };
        let mut session = Session::new(&mock, Some(unit(42)));
        assert_eq!(session.set_bias(true).is_err(), fail_on);
        if fail_on {
            assert_eq!(*mock.calls.borrow(), ["ON", "OFF"]);
        }
        drop(session);
        assert_eq!(*mock.calls.borrow(), ["ON", "OFF"]);
    }
}

#[test]
fn failed_on_and_failed_rollback_leave_cleanup_armed() {
    let mock = Mock {
        fail_on: true,
        off_failures: Cell::new(2),
        ..Mock::default()
    };
    let mut session = Session::new(&mock, None);
    let error = session.set_bias(true).expect_err("unconfirmed");
    assert!(error.to_string().contains("OFF unconfirmed"));
    drop(session);
    assert_eq!(*mock.calls.borrow(), ["ON", "OFF", "OFF", "OFF"]);
}

#[test]
fn cleanup_reports_both_errors_and_still_releases_the_receiver() {
    let mock = Mock {
        fail_rx: true,
        off_failures: Cell::new(4),
        ..Mock::default()
    };
    let mut session = Session::new(&mock, None);
    session.set_bias(true).expect("ON");
    let error = session.shutdown().expect_err("unconfirmed").to_string();
    assert!(error.contains("OFF unconfirmed") && error.contains(STOP_FAILED));
    assert!(
        mock.calls
            .borrow()
            .starts_with(&["ON", "OFF", "OFF", "stop"])
    );
}

#[test]
fn named_open_never_falls_back_to_first_available() {
    let mock = Mock::default();
    let asked = RefCell::new(Vec::new());
    let only_first = |selected: Option<NonZeroU64>| {
        asked.borrow_mut().push(selected);
        match selected {
            None => Ok(&mock),
            Some(_) => Err(super::SourceError::OpenFailed("ambiguous".into())),
        }
    };
    assert!(Session::open(Some(unit(42)), only_first).is_err());
    // Zero is a wildcard on some driver paths. The serial's type keeps
    // it from the opener: `parse_device_serial` is where it is refused.
    assert_eq!(*asked.borrow(), [Some(unit(42))]);
    assert!(mock.calls.borrow().is_empty());
    let session = Session::open(None, only_first).expect("explicit wildcard");
    assert!(session.serial.is_none());
}

#[test]
fn startup_and_cleanup_errors_remain_distinguishable() {
    for failure in ["configure", ON_FAILED, "RX failed"] {
        let mock = Mock {
            fail_on: failure == ON_FAILED,
            fail_rx: true,
            ..Mock::default()
        };
        let result = Session::new(&mock, Some(unit(42))).start(
            true,
            |_| {
                if failure == "configure" {
                    Err(super::SourceError::TuneFailed("configure".into()))
                } else {
                    Ok(2_500_000)
                }
            },
            |_, _| {
                if failure == "RX failed" {
                    Err(super::SourceError::OpenFailed("RX failed".into()))
                } else {
                    Ok(())
                }
            },
        );
        assert!(
            matches!(result,
                Err(super::SourceError::StartCleanupFailed {start, cleanup})
                if start.contains(failure) && cleanup.contains(STOP_FAILED)
            ),
            "expected a distinct release error for {failure}"
        );
        assert!(mock.calls.borrow().contains(&"stop"));
    }
}

#[test]
fn pre_rx_errors_clean_up_the_claimed_handle() {
    for fail_config in [false, true] {
        let mock = Mock::default();
        let session = Session::open(Some(unit(42)), |selected| {
            assert_eq!(selected, Some(unit(42)));
            Ok(&mock)
        })
        .expect("verified");
        let result = session.start(
            true,
            |device| {
                device.calls.borrow_mut().push("configure");
                if fail_config {
                    return Err(super::SourceError::TuneFailed("gain".into()));
                }
                Ok(2_500_000)
            },
            |device, _| {
                device.calls.borrow_mut().push("start");
                Err::<(), _>(super::SourceError::OpenFailed("RX failed".into()))
            },
        );
        assert!(result.is_err());
        if fail_config {
            assert_eq!(*mock.calls.borrow(), ["configure", "OFF", "stop"]);
        } else {
            assert_eq!(*mock.calls.borrow(), ["configure", "OFF", "start", "stop"]);
        }
    }
}
