//! What failed, for every request to the receiver whose failure the
//! adapter reports. A call site names the operation and keeps the
//! driver's error as it is. `From<Failure> for SourceError` is the one
//! place that chooses the shared variant and writes the text.

use super::format_device_serial;
use super::gain::ProgramError;
use super::rx::Setting;
use libairspy_rs::{Error, SelectionError};
use sdr_types::SourceError;

/// Hz → MHz divisor for user-facing frequency text.
const HERTZ_PER_MHZ: f64 = 1_000_000.0;

/// A request of the configuration at Play, before reception starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// The format in which the driver delivers samples.
    SampleType,
    /// Reading the rates that the firmware offers.
    RateTable,
    /// Selecting one of them.
    Rate,
}

impl Step {
    fn name(self) -> &'static str {
        match self {
            Self::SampleType => "set_sample_type",
            Self::RateTable => "Airspy rate discovery",
            Self::Rate => "select_samplerate",
        }
    }
}

/// What could not be confirmed while the receiver was released. The two
/// fail independently.
#[derive(Debug)]
pub(super) enum Unreleased {
    /// Antenna power: bias-T OFF failed, and failed again when retried.
    Power(Error),
    /// The receiver's RX mode or its workers, as the stop report words it.
    Rx(String),
    Both {
        power: Error,
        rx: String,
    },
}

impl Unreleased {
    /// `None` if both were confirmed.
    pub fn of(power: Result<(), Error>, rx: Result<(), String>) -> Option<Self> {
        match (power, rx) {
            (Ok(()), Ok(())) => None,
            (Err(power), Ok(())) => Some(Self::Power(power)),
            (Ok(()), Err(rx)) => Some(Self::Rx(rx)),
            (Err(power), Err(rx)) => Some(Self::Both { power, rx }),
        }
    }

    fn parts(self) -> (Option<Error>, Option<String>) {
        match self {
            Self::Power(power) => (Some(power), None),
            Self::Rx(rx) => (None, Some(rx)),
            Self::Both { power, rx } => (Some(power), Some(rx)),
        }
    }
}

#[derive(Debug)]
pub(super) enum Failure {
    /// "First available" found no receiver that it could open.
    Open(Error),
    /// The selected unit could not be opened.
    Select { serial: u64, error: SelectionError },
    /// The search for connected units failed. Nothing was opened.
    Scan(Error),
    /// A request of the configuration at Play.
    Configure { step: Step, error: Error },
    /// The receiver did not take the frequency of a start. The frequency
    /// is the one on display.
    StartTune { display_hz: f64, error: Error },
    /// The gain preset of a start.
    GainSetup(ProgramError),
    /// A gain change on the playing receiver. `restore` is the result of
    /// programming the previous preset again.
    Gain {
        change: ProgramError,
        restore: Result<(), ProgramError>,
    },
    /// The request that starts reception.
    Start(Error),
    /// A frequency or a rate that the playing receiver did not take.
    Refused { setting: Setting, error: Error },
    /// Bias-T ON failed. `off` is the result of switching power off again.
    PowerOn {
        error: Error,
        off: Result<(), Error>,
    },
    /// Bias-T OFF failed, and failed again when retried.
    PowerOff(Error),
    /// Reception ended by itself, and the receiver was released in full.
    Ended(String),
    /// The receiver could not be released in full. `cause` is why
    /// reception had ended by itself, if it had.
    Release {
        cause: Option<String>,
        unreleased: Unreleased,
    },
}

impl From<Failure> for SourceError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Open(error) | Failure::Scan(error) => Self::OpenFailed(error.to_string()),
            Failure::Select { serial, error } => Self::OpenFailed(format!(
                "Airspy {}: {error}. Check the Airspy Unit selection.",
                format_device_serial(serial)
            )),
            Failure::Configure { step, error } => {
                Self::OpenFailed(format!("{}: {error}", step.name()))
            }
            Failure::StartTune { display_hz, error } => {
                Self::TuneFailed(format!("{:.3} MHz: {error}", display_hz / HERTZ_PER_MHZ))
            }
            Failure::GainSetup(error) => {
                Self::OpenFailed(format!("Airspy gain setup failed: {error}"))
            }
            Failure::Gain { change, restore } => gain(&change, restore),
            Failure::Start(error) => Self::OpenFailed(format!("start_rx: {error}")),
            Failure::Refused { setting, error } => refused(setting, &error),
            Failure::PowerOn { error, off } => {
                let recovery = match off {
                    Ok(()) => "bias-T switched off".to_owned(),
                    Err(off) => Self::from(Failure::PowerOff(off)).to_string(),
                };
                Self::TuneFailed(format!("Airspy bias-T enable failed ({error}), {recovery}"))
            }
            Failure::PowerOff(error) => Self::TuneFailed(format!(
                "Airspy bias-T OFF unconfirmed after retry ({error}). Antenna power may still be on."
            )),
            Failure::Ended(why) => Self::RxTerminated(why),
            Failure::Release { cause, unreleased } => release(cause, unreleased),
        }
    }
}

fn gain(change: &ProgramError, restore: Result<(), ProgramError>) -> SourceError {
    match restore {
        Ok(()) => SourceError::InvalidParameter(format!("{change}. Previous Airspy gain restored")),
        Err(restore) => SourceError::GainRestoreFailed {
            change: change.to_string(),
            restore: restore.to_string(),
        },
    }
}

fn refused(setting: Setting, error: &Error) -> SourceError {
    match setting {
        Setting::Frequency(hz) => SourceError::TuneFailed(format!("Airspy {hz} Hz: {error}")),
        Setting::RateIndex(index) => {
            SourceError::InvalidParameter(format!("Airspy rate index {index}: {error}"))
        }
    }
}

fn release(cause: Option<String>, unreleased: Unreleased) -> SourceError {
    let (power, rx) = unreleased.parts();
    let power = power.map(|error| SourceError::from(Failure::PowerOff(error)).to_string());
    let rx = rx.map(|error| format!("Airspy RX shutdown failed ({error})"));
    let issues: Vec<_> = cause.into_iter().chain(power).chain(rx).collect();
    SourceError::ReadFailed(issues.join(". "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use libairspy_rs::TransferError;

    const SERIAL: u64 = 0x0123_4567_89AB_CDEF;
    const NOT_FOUND: &str = "AIRSPY_ERROR_NOT_FOUND (-5): device not found";
    const STALL: &str = "AIRSPY_ERROR_LIBUSB (-1000): endpoint stalled";

    fn text(failure: Failure) -> String {
        SourceError::from(failure).to_string()
    }

    /// The opens and the unit scan go to the USB bus, and the driver
    /// refuses a sample type only on a handle that is receiving. No test
    /// on the simulated radio reaches these four, so their texts are
    /// stated here. `tests/simulated/texts.rs` has every other one, and
    /// each of those begins with the words of its shared variant.
    #[test]
    fn failures_that_the_simulated_radio_cannot_produce_keep_their_text() {
        assert_eq!(
            text(Failure::Open(Error::NotFound)),
            format!("device open failed: {NOT_FOUND}")
        );
        assert_eq!(
            text(Failure::Scan(Error::NotFound)),
            format!("device open failed: {NOT_FOUND}")
        );
        assert_eq!(
            text(Failure::Select {
                serial: SERIAL,
                error: SelectionError::NoMatch,
            }),
            "device open failed: Airspy 0123456789ABCDEF: no matching Airspy found. Check the \
             Airspy Unit selection."
        );
        assert_eq!(
            text(Failure::Configure {
                step: Step::SampleType,
                error: Error::Busy,
            }),
            "device open failed: set_sample_type: AIRSPY_ERROR_BUSY (-6): device busy"
        );
    }

    /// A release reports why reception had ended, then antenna power, then
    /// the receiver, each only if there is something to say.
    #[test]
    fn a_release_lists_the_cause_then_power_then_the_receiver() {
        let power = "tune failed: Airspy bias-T OFF unconfirmed after retry";
        let warning = "Antenna power may still be on.";
        let release = |cause: Option<&str>, power, rx| {
            let unreleased = Unreleased::of(power, rx).expect("something failed");
            text(Failure::Release {
                cause: cause.map(str::to_owned),
                unreleased,
            })
        };
        let stalled = || Err(Error::from(TransferError::Stall));
        let rx = || Err("receiver OFF unconfirmed".to_owned());
        assert_eq!(
            release(None, stalled(), Ok(())),
            format!("read failed: {power} ({STALL}). {warning}")
        );
        assert_eq!(
            release(None, Ok(()), rx()),
            "read failed: Airspy RX shutdown failed (receiver OFF unconfirmed)"
        );
        assert_eq!(
            release(Some("Airspy RX ended. unplugged"), stalled(), rx()),
            format!(
                "read failed: Airspy RX ended. unplugged. {power} ({STALL}). {warning}. Airspy \
                 RX shutdown failed (receiver OFF unconfirmed)"
            )
        );
        assert!(Unreleased::of(Ok(()), Ok(())).is_none());
    }
}
