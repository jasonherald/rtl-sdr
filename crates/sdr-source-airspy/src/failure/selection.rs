//! Why a unit that was selected by its serial could not be opened, in
//! words for the user (#1096). The driver's selection error says which
//! stage failed and which radio the failure is about. Only a unit that is
//! not connected is a reason to look at the selection again.

use super::plain;
use crate::format_device_serial;
use libairspy_rs::{RadioRole, SelectionError, UsbLocation};

/// What a radio without a usable serial descriptor fails with. The driver
/// has no error for it.
const UNUSABLE_SERIAL: &str = "its USB serial is missing or malformed";

/// The text for a failed open of the unit with `serial`.
///
/// The driver's own text is never shown: where a variant holds a driver
/// error, that text has the C constant in it. The driver can add
/// variants, and `open_verified` does not return every one that it has.
/// Those say only that the open failed.
pub(super) fn said(serial: u64, error: &SelectionError) -> String {
    let selected = format!("Airspy {}", format_device_serial(serial));
    match error {
        SelectionError::NoMatch => {
            format!("{selected} is not connected. Plug it in or choose another unit")
        }
        SelectionError::Scan(error) => {
            format!("Could not search for Airspy units: {}", plain(error))
        }
        SelectionError::Open { radio, role, error }
        | SelectionError::SerialRead { radio, role, error } => {
            about(&selected, radio, *role, &plain(error))
        }
        SelectionError::UnusableSerial { radio, role } => {
            about(&selected, radio, *role, UNUSABLE_SERIAL)
        }
        SelectionError::Ambiguous => format!(
            "More than one connected radio reports serial {}. Connect only one",
            format_device_serial(serial)
        ),
        SelectionError::Claim { error, .. }
        | SelectionError::Identity { error, .. }
        | SelectionError::Device(error) => not_opened(&selected, &plain(error)),
        SelectionError::Mismatch { board, .. } => format!(
            "{selected} reports a different board serial ({}). The unit was not opened",
            format_device_serial(*board)
        ),
        _ => format!("{selected} could not be opened"),
    }
}

/// The selected unit is the one at fault.
fn not_opened(selected: &str, cause: &str) -> String {
    format!("{selected} could not be opened: {cause}")
}

/// A radio that the scan could not open or identify. Only the requested
/// one is the selected unit. Another one is in the way of a correct
/// selection, and one whose serial the scan could not read may be either.
/// A role that the driver adds is treated like that last one.
fn about(selected: &str, radio: &UsbLocation, role: RadioRole, cause: &str) -> String {
    match (role, radio.serial()) {
        (RadioRole::Requested, _) => not_opened(selected, cause),
        (RadioRole::Other, Some(other)) => format!(
            "Another Airspy ({}) is in the way: {cause}. Unplug it, or fix access to it",
            format_device_serial(other)
        ),
        _ => format!(
            "An Airspy at USB bus {} address {} cannot be identified: {cause}. If it is not the \
             unit you want, unplug it",
            radio.bus_id(),
            radio.device_address()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libairspy_rs::{Error, TransferError};

    const SERIAL: u64 = 0x0123_4567_89AB_CDEF;
    const NEIGHBOUR: u64 = 0x0000_0000_0000_0007;
    const SELECTED: &str = "Airspy 0123456789ABCDEF";
    const STALL: &str = "endpoint stalled";
    /// Where the scan found the radio that an error names.
    const BUS: &str = "001";
    const ADDRESS: u8 = 9;

    fn stalled() -> Error {
        Error::from(TransferError::Stall)
    }

    fn at(serial: Option<u64>) -> UsbLocation {
        UsbLocation::new(BUS, ADDRESS, serial)
    }

    /// The three stages that name a radio, each for a radio in `role`.
    fn stages(role: RadioRole, serial: Option<u64>) -> [(SelectionError, &'static str); 3] {
        let open = SelectionError::Open {
            radio: at(serial),
            role,
            error: stalled(),
        };
        let read = SelectionError::SerialRead {
            radio: at(serial),
            role,
            error: stalled(),
        };
        let unusable = SelectionError::UnusableSerial {
            radio: at(serial),
            role,
        };
        [(open, STALL), (read, STALL), (unusable, UNUSABLE_SERIAL)]
    }

    /// The errors that name no radio of the scan, with their whole texts.
    fn without_a_radio() -> Vec<(SelectionError, String)> {
        let mismatch = SelectionError::Mismatch {
            descriptor: SERIAL,
            board: NEIGHBOUR,
        };
        let claim = SelectionError::Claim {
            serial: SERIAL,
            error: stalled(),
        };
        let identity = SelectionError::Identity {
            serial: SERIAL,
            error: stalled(),
        };
        let not_opened = format!("{SELECTED} could not be opened: {STALL}");
        vec![
            (
                SelectionError::NoMatch,
                format!("{SELECTED} is not connected. Plug it in or choose another unit"),
            ),
            (
                SelectionError::Scan(stalled()),
                format!("Could not search for Airspy units: {STALL}"),
            ),
            (
                SelectionError::Ambiguous,
                "More than one connected radio reports serial 0123456789ABCDEF. Connect only one"
                    .to_owned(),
            ),
            (
                mismatch,
                format!(
                    "{SELECTED} reports a different board serial (0000000000000007). The unit \
                     was not opened"
                ),
            ),
            (claim, not_opened.clone()),
            (identity, not_opened),
        ]
    }

    /// The three stages that name a radio, for a radio in each role.
    fn with_a_radio() -> Vec<(SelectionError, String)> {
        let mut all = Vec::new();
        for (error, cause) in stages(RadioRole::Requested, Some(SERIAL)) {
            all.push((error, format!("{SELECTED} could not be opened: {cause}")));
        }
        for (error, cause) in stages(RadioRole::Other, Some(NEIGHBOUR)) {
            let text = format!(
                "Another Airspy (0000000000000007) is in the way: {cause}. Unplug it, or fix \
                 access to it"
            );
            all.push((error, text));
        }
        for (error, cause) in stages(RadioRole::Unknown, None) {
            let text = format!(
                "An Airspy at USB bus {BUS} address {ADDRESS} cannot be identified: {cause}. If \
                 it is not the unit you want, unplug it"
            );
            all.push((error, text));
        }
        all
    }

    /// Every error that `open_verified` returns, with its whole text.
    fn reachable() -> Vec<(SelectionError, String)> {
        let mut all = without_a_radio();
        all.extend(with_a_radio());
        all
    }

    #[test]
    fn each_reachable_selection_error_has_its_own_sentence() {
        let all = reachable();
        assert_eq!(all.len(), 15);
        for (error, text) in all {
            assert_eq!(said(SERIAL, &error), text, "{error:?}");
        }
    }

    /// The selection is right in every case but one, and the driver's own
    /// text, which can hold the C constant, is never shown.
    #[test]
    fn only_a_unit_that_is_not_connected_suggests_another_unit() {
        for (error, _) in reachable() {
            let text = said(SERIAL, &error);
            let about_the_selection = matches!(error, SelectionError::NoMatch);
            assert_eq!(text.contains("choose another unit"), about_the_selection);
            assert!(!text.contains("Check the Airspy Unit selection"), "{text}");
            assert!(!text.contains("AIRSPY_ERROR_"), "{text}");
            assert!(!text.ends_with('.') && !text.contains(".."), "{text}");
        }
    }

    /// A failed claim is about the selected unit, and its cause reads in
    /// the words that every driver error gets. A unit that another
    /// program holds fails here with `ErrorKind::InUse`, which comes only
    /// from an error of the USB library that this crate cannot build. An
    /// unplugged unit takes the same path through `plain`.
    #[test]
    fn a_failed_claim_says_its_cause_in_plain_words() {
        let unplugged = SelectionError::Claim {
            serial: SERIAL,
            error: Error::from(TransferError::Disconnected),
        };
        assert_eq!(
            said(SERIAL, &unplugged),
            format!("{SELECTED} could not be opened: The Airspy was unplugged")
        );
    }

    /// `open_verified` does not return these, and the driver can add
    /// variants. None of them shows the driver's own text.
    #[test]
    fn an_error_without_a_sentence_of_its_own_says_that_the_open_failed() {
        let plain_open = format!("{SELECTED} could not be opened");
        assert_eq!(said(SERIAL, &SelectionError::ZeroSerial), plain_open);
        assert_eq!(said(SERIAL, &SelectionError::Unidentified), plain_open);
        assert_eq!(
            said(SERIAL, &SelectionError::Device(stalled())),
            format!("{plain_open}: {STALL}")
        );
        // The driver gives a radio whose serial the scan read a role of
        // its own, and one without a serial the unknown role. The other
        // two pairs name the place and blame no unit, as a role that the
        // driver adds later does.
        let unexpected = [
            (RadioRole::Unknown, Some(NEIGHBOUR)),
            (RadioRole::Other, None),
        ];
        for (role, serial) in unexpected {
            for (error, _) in stages(role, serial) {
                let text = said(SERIAL, &error);
                let place = format!("An Airspy at USB bus {BUS} address {ADDRESS} ");
                assert!(text.starts_with(&place), "{text}");
            }
        }
    }
}
