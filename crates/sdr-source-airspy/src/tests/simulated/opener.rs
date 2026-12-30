//! Which of the driver's two open calls a selection makes, and what a
//! failed one becomes. The calls scan the USB bus, so stand-ins take
//! their place here and hand out the simulated radio.
use super::*;
use std::cell::RefCell;

const SERIAL: u64 = 0x1234_5678_9ABC_DEF0;

/// What the stand-ins for the driver were asked.
#[derive(Debug, PartialEq)]
enum Asked {
    FirstAvailable,
    Serial(u64),
}

/// Open through stand-ins that record what they were asked. Each hands
/// out `radio`, or fails as the driver does when it finds no unit.
fn open_recorded(
    selected: Option<NonZeroU64>,
    radio: Option<&SimulatedRadio>,
) -> (Vec<Asked>, Result<Device, SourceError>) {
    let asked = RefCell::new(Vec::new());
    let opened = open_with(
        selected,
        || {
            asked.borrow_mut().push(Asked::FirstAvailable);
            radio.map(SimulatedRadio::open).ok_or(Error::NotFound)
        },
        |serial| {
            asked.borrow_mut().push(Asked::Serial(serial));
            radio
                .map(SimulatedRadio::open)
                .ok_or(SelectionError::NoMatch)
        },
    );
    (asked.into_inner(), opened)
}

/// The text of a failure as it leaves the adapter.
fn said(failure: Failure) -> String {
    SourceError::from(failure).to_string()
}

#[test]
fn a_selected_serial_asks_the_driver_for_that_unit_and_no_other() {
    let radio = SimulatedRadio::r2();
    let (asked, opened) = open_recorded(Some(unit(SERIAL)), Some(&radio));
    assert_eq!(asked, [Asked::Serial(SERIAL)]);
    assert!(opened.is_ok());
}

#[test]
fn no_selection_asks_the_driver_for_the_first_available_unit() {
    let radio = SimulatedRadio::r2();
    let (asked, opened) = open_recorded(None, Some(&radio));
    assert_eq!(asked, [Asked::FirstAvailable]);
    assert!(opened.is_ok());
}

/// A selected unit that is not there is not replaced by another one, and
/// the failure names the serial that was asked for.
#[test]
fn a_selected_unit_that_cannot_be_opened_fails_with_its_serial() {
    let (asked, opened) = open_recorded(Some(unit(SERIAL)), None);
    assert_eq!(asked, [Asked::Serial(SERIAL)]);
    let error = opened.err().map(|error| error.to_string());
    let select = Failure::Select {
        serial: SERIAL,
        error: SelectionError::NoMatch,
    };
    assert_eq!(error, Some(said(select)));
}

#[test]
fn no_first_available_unit_fails_as_an_open_without_a_serial() {
    let (asked, opened) = open_recorded(None, None);
    assert_eq!(asked, [Asked::FirstAvailable]);
    let error = opened.err().map(|error| error.to_string());
    assert_eq!(error, Some(said(Failure::Open(Error::NotFound))));
}
