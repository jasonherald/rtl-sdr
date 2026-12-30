//! What failed, for every request to the receiver whose failure the
//! adapter reports, and the words in which the user reads it. A call site
//! names the operation and keeps the driver's error as it is. The
//! `Display` of a [`Failure`] is the whole text of that failure, and
//! `From<Failure> for SourceError` is the one place that chooses the
//! shared variant.
//!
//! No text ends with a full stop. The shared variants and the controller
//! put their own separators after it.

mod selection;

use super::gain::ProgramError;
use super::rx::Request;
use libairspy_rs::{Error, ErrorKind, SelectionError};
use sdr_types::{PowerState, SourceError};

/// Hz → MHz divisor for user-facing frequency text.
const HERTZ_PER_MHZ: f64 = 1_000_000.0;
/// Samples per second per Msps, for user-facing rate text.
const SPS_PER_MSPS: f64 = 1_000_000.0;

/// The rate of a start and a rate change on the playing receiver fail in
/// these words. The change names its rate after them.
const RATE_REFUSED: &str = "Could not set the sample rate";

/// What a request to a receiver that is gone fails with.
const UNPLUGGED: &str = "The Airspy was unplugged";

/// A driver error in words for the user. The driver's own `Display`
/// starts with the C constant and its code, as in
/// `AIRSPY_ERROR_NOT_FOUND (-5): device not found`, for people who know
/// the C library. Wherever the adapter writes a text around a driver
/// error, it words the error through this function.
pub(super) fn plain(error: &Error) -> String {
    worded(error.kind(), &error.message().to_string())
}

/// The wording is chosen from the kind and the message, which every
/// driver error has. `Error::Usb` holds an error of the USB library,
/// which this crate cannot build for a test.
///
/// `ErrorKind::InUse` is a radio that something outside this handle
/// holds. `ErrorKind::Busy` is a conflict inside this handle and keeps
/// the driver's message. The driver can add kinds, and they keep it too.
fn worded(kind: ErrorKind, message: &str) -> String {
    let words = match kind {
        ErrorKind::NotFound => "No Airspy found. Check the USB cable",
        ErrorKind::InUse => "The Airspy is in use by another program",
        ErrorKind::PermissionDenied => "No permission to open the Airspy. Check its udev rule",
        ErrorKind::Disconnected => UNPLUGGED,
        _ => message,
    };
    words.to_owned()
}

/// Whether a request failed because the receiver is no longer connected.
pub(super) fn unplugged(error: &Error) -> bool {
    error.kind() == ErrorKind::Disconnected
}

/// Why the search for connected Airspy units failed. Nothing was opened,
/// so this is not one of the shared receiver errors. Its `Display` is the
/// whole text for the user.
#[derive(Debug, thiserror::Error)]
#[error("{}", plain(.0))]
pub struct ScanError(pub(super) Error);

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
    fn failed(self) -> &'static str {
        match self {
            Self::SampleType => "Could not set the sample format",
            Self::RateTable => "Could not read the sample rates",
            Self::Rate => RATE_REFUSED,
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

    fn parts(&self) -> (Option<&Error>, Option<&str>) {
        match self {
            Self::Power(power) => (Some(power), None),
            Self::Rx(rx) => (None, Some(rx)),
            Self::Both { power, rx } => (Some(power), Some(rx)),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum Failure {
    /// "First available" found no receiver that it could open. The shared
    /// variant says that the open failed, so the text is only the reason.
    #[error("{}", plain(.0))]
    Open(Error),
    /// The selected unit could not be opened.
    #[error("{}", selection::said(*.serial, .error))]
    Select { serial: u64, error: SelectionError },
    /// A request of the configuration at Play.
    #[error("{}: {}", .step.failed(), plain(.error))]
    Configure { step: Step, error: Error },
    /// The receiver did not take the frequency of a start. The frequency
    /// is the one on display.
    #[error("{}: {}", megahertz(*.display_hz), plain(.error))]
    StartTune { display_hz: f64, error: Error },
    /// The gain preset of a start.
    #[error("Airspy gain setup failed: {0}")]
    GainSetup(ProgramError),
    /// A gain change on the playing receiver. `restore` is the result of
    /// programming the previous preset again.
    #[error("{}", gain(.change, .restore.as_ref()))]
    Gain {
        change: ProgramError,
        restore: Result<(), ProgramError>,
    },
    /// The request that starts reception.
    #[error("Could not start reception: {}", plain(.0))]
    Start(Error),
    /// A frequency or a rate that the playing receiver did not take.
    #[error("{}: {}", refused(*.request), plain(.error))]
    Refused { request: Request, error: Error },
    /// Bias-T ON failed. `off` is the result of switching power off again.
    #[error("Airspy bias-T enable failed ({}), {}", plain(.error), recovery(.off.as_ref()))]
    PowerOn {
        error: Error,
        off: Result<(), Error>,
    },
    /// Bias-T OFF failed, and failed again when retried.
    #[error("{}", power_unconfirmed(.0))]
    PowerOff(Error),
    /// Reception ended by itself, and the receiver was released in full.
    #[error("{0}")]
    Ended(String),
    /// The receiver could not be released in full. `cause` is why
    /// reception had ended by itself, if it had.
    #[error("{}", release(.cause.as_deref(), .unreleased))]
    Release {
        cause: Option<String>,
        unreleased: Unreleased,
    },
    /// The receiver was found unplugged when it was released. `cause` is
    /// why reception had ended by itself, if it had. What could not be
    /// confirmed follows from the unplug and goes to the log only.
    #[error("{}", .cause.as_deref().unwrap_or(UNPLUGGED))]
    Unplugged {
        cause: Option<String>,
        unreleased: Option<Unreleased>,
    },
}

impl Failure {
    /// Whether the receiver is gone. Where a request was followed by one
    /// that undoes it, the later one tells: a receiver that acknowledged
    /// it is still there. A failed open had no connection to lose.
    fn lost_the_receiver(&self) -> bool {
        match self {
            Self::Configure { error, .. }
            | Self::StartTune { error, .. }
            | Self::Refused { error, .. }
            | Self::Start(error)
            | Self::PowerOn {
                off: Err(error), ..
            }
            | Self::PowerOff(error) => unplugged(error),
            Self::GainSetup(program)
            | Self::Gain {
                restore: Err(program),
                ..
            } => unplugged(program.driver_error()),
            Self::Unplugged { .. } => true,
            Self::Open(_)
            | Self::Select { .. }
            | Self::Gain {
                restore: Ok(()), ..
            }
            | Self::PowerOn { off: Ok(()), .. }
            | Self::Ended(_)
            | Self::Release { .. } => false,
        }
    }
}

impl From<Failure> for SourceError {
    /// The text that leaves the adapter says a driver error in plain
    /// words, so the failure goes to the log here with the error as the
    /// driver made it.
    fn from(failure: Failure) -> Self {
        tracing::warn!(detail = ?failure, "Airspy: {failure}");
        let text = failure.to_string();
        if failure.lost_the_receiver() {
            return Self::Disconnected { cause: text };
        }
        match failure {
            Failure::Open(_)
            | Failure::Select { .. }
            | Failure::Configure { .. }
            | Failure::GainSetup(_)
            | Failure::Start(_) => Self::OpenFailed(text),
            Failure::StartTune { .. }
            | Failure::Refused {
                request: Request::Frequency { .. },
                ..
            } => Self::TuneFailed(text),
            // Power is off only if an OFF request was acknowledged after
            // the failure.
            Failure::PowerOn { off: Ok(()), .. } => Self::AntennaPower {
                state: PowerState::Off,
                cause: text,
            },
            Failure::PowerOn { off: Err(_), .. } | Failure::PowerOff(_) => Self::AntennaPower {
                state: PowerState::Unknown,
                cause: text,
            },
            Failure::Refused {
                request: Request::Rate { .. },
                ..
            }
            | Failure::Gain {
                restore: Ok(()), ..
            } => Self::InvalidParameter(text),
            Failure::Gain {
                change,
                restore: Err(restore),
            } => restore_failed(&change, &restore),
            Failure::Ended(_) => Self::RxTerminated(text),
            Failure::Release { .. } => Self::ReadFailed(text),
            Failure::Unplugged { .. } => Self::Disconnected { cause: text },
        }
    }
}

fn gain(change: &ProgramError, restore: Result<&(), &ProgramError>) -> String {
    match restore {
        Ok(()) => format!("{change}. Previous Airspy gain restored"),
        Err(restore) => restore_failed(change, restore).to_string(),
    }
}

/// The shared variant words the two failures of a gain change that could
/// not be undone. The text of the failure is that of the shared variant.
fn restore_failed(change: &ProgramError, restore: &ProgramError) -> SourceError {
    SourceError::GainRestoreFailed {
        change: change.to_string(),
        restore: restore.to_string(),
    }
}

/// A frequency on display, as a failed start and a refused tune write it.
fn megahertz(display_hz: f64) -> String {
    format!("{:.3} MHz", display_hz / HERTZ_PER_MHZ)
}

/// The request in the user's terms: the frequency on display, which under
/// a converter offset is not the tuner's, and the rate as the status bar
/// writes it.
fn refused(request: Request) -> String {
    match request {
        Request::Frequency { display_hz, .. } => megahertz(display_hz),
        Request::Rate { hz, .. } => format!("{RATE_REFUSED} to {:.1} Msps", hz / SPS_PER_MSPS),
    }
}

fn recovery(off: Result<&(), &Error>) -> String {
    match off {
        Ok(()) => "bias-T switched off".to_owned(),
        Err(off) => power_unconfirmed(off),
    }
}

fn power_unconfirmed(error: &Error) -> String {
    let why = plain(error);
    format!("Airspy bias-T OFF unconfirmed after retry ({why}). Antenna power may still be on")
}

/// Why reception had ended, then antenna power, then the receiver, each
/// only if there is something to say.
fn release(cause: Option<&str>, unreleased: &Unreleased) -> String {
    let (power, rx) = unreleased.parts();
    let power = power.map(power_unconfirmed);
    let rx = rx.map(|report| format!("Airspy RX shutdown failed ({report})"));
    let cause = cause.map(str::to_owned);
    let issues: Vec<_> = cause.into_iter().chain(power).chain(rx).collect();
    issues.join(". ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use libairspy_rs::TransferError;

    const SERIAL: u64 = 0x0123_4567_89AB_CDEF;
    const STALL: &str = "endpoint stalled";
    /// A frequency inside the tuner's range.
    const TUNED_HZ: u32 = 100_000_000;
    /// The R2's first rate.
    const RATE_HZ: f64 = 10_000_000.0;
    /// Every kind that the driver has, and the words of the four that the
    /// user can do something about.
    const KINDS: [(ErrorKind, Option<&str>); 12] = [
        (ErrorKind::InvalidArgument, None),
        (
            ErrorKind::NotFound,
            Some("No Airspy found. Check the USB cable"),
        ),
        (
            ErrorKind::PermissionDenied,
            Some("No permission to open the Airspy. Check its udev rule"),
        ),
        (
            ErrorKind::InUse,
            Some("The Airspy is in use by another program"),
        ),
        (ErrorKind::Disconnected, Some("The Airspy was unplugged")),
        (ErrorKind::Busy, None),
        (ErrorKind::Unsupported, None),
        (ErrorKind::Rejected, None),
        (ErrorKind::TimedOut, None),
        (ErrorKind::Protocol, None),
        (ErrorKind::Internal, None),
        (ErrorKind::Other, None),
    ];

    fn stalled() -> Error {
        Error::from(TransferError::Stall)
    }

    fn text(failure: Failure) -> String {
        SourceError::from(failure).to_string()
    }

    /// Every driver error that this crate can build. `Error::Usb` holds an
    /// error of the USB library, which it cannot.
    fn driver_errors() -> Vec<Error> {
        let transfers = [
            TransferError::Cancelled,
            TransferError::Stall,
            TransferError::Disconnected,
            TransferError::Fault,
            TransferError::InvalidArgument,
            TransferError::Unknown(7),
        ];
        let mut errors: Vec<_> = transfers.into_iter().map(Error::from).collect();
        errors.extend([
            Error::InvalidParam,
            Error::AmbiguousSerial { serial: SERIAL },
            Error::NotFound,
            Error::Busy,
            Error::NoMem,
            Error::Unsupported,
            Error::TransferLengthMismatch {
                expected: 4,
                actual: 3,
            },
            Error::InvalidSamplerateCount { count: 0 },
            Error::InvalidSamplerate { index: 1, hz: 0 },
            Error::Thread,
            Error::StreamingThread,
            Error::StreamingStopped,
            Error::Other,
        ]);
        errors
    }

    /// One failure of every variant that holds one driver error or none.
    fn single_failures() -> Vec<Failure> {
        let step = |step| Failure::Configure {
            step,
            error: stalled(),
        };
        let refused = |request| Failure::Refused {
            request,
            error: stalled(),
        };
        let select = Failure::Select {
            serial: SERIAL,
            error: SelectionError::NoMatch,
        };
        let tune = Failure::StartTune {
            display_hz: f64::from(TUNED_HZ),
            error: stalled(),
        };
        vec![
            Failure::Open(stalled()),
            select,
            step(Step::SampleType),
            step(Step::RateTable),
            step(Step::Rate),
            tune,
            Failure::GainSetup(ProgramError::MixerAgc(stalled())),
            Failure::Start(stalled()),
            refused(Request::direct(TUNED_HZ)),
            refused(Request::Rate {
                index: 0,
                hz: RATE_HZ,
            }),
            Failure::PowerOff(stalled()),
            Failure::Ended("Airspy RX ended. unplugged".to_owned()),
        ]
    }

    /// Both results of each variant that holds a second one, and a release
    /// with everything to report.
    fn paired_failures() -> Vec<Failure> {
        let gain = |restore| Failure::Gain {
            change: ProgramError::LnaAgc(stalled()),
            restore,
        };
        let power_on = |off| Failure::PowerOn {
            error: stalled(),
            off,
        };
        let not_restored = ProgramError::Linearity {
            step: 3,
            error: stalled(),
        };
        let release = Failure::Release {
            cause: Some("Airspy RX ended. unplugged".to_owned()),
            unreleased: Unreleased::Both {
                power: stalled(),
                rx: "receiver OFF unconfirmed".to_owned(),
            },
        };
        vec![
            gain(Ok(())),
            gain(Err(not_restored)),
            power_on(Ok(())),
            power_on(Err(stalled())),
            release,
        ]
    }

    fn failures() -> Vec<Failure> {
        let mut all = single_failures();
        all.extend(paired_failures());
        all
    }

    #[test]
    fn no_airspy_attached_reads_plainly() {
        let text = text(Failure::Open(Error::NotFound));
        assert_eq!(
            text,
            "device open failed: No Airspy found. Check the USB cable"
        );
        assert!(!text.contains("AIRSPY_ERROR_"), "{text}");
        assert!(!text.contains(|c: char| c.is_ascii_digit()), "{text}");
    }

    #[test]
    fn a_kind_reads_as_its_advice_or_else_as_the_drivers_message() {
        let message = "the driver's message";
        for (kind, advice) in KINDS {
            assert_eq!(worded(kind, message), advice.unwrap_or(message), "{kind:?}");
        }
        // A conflict inside this handle is not another program.
        assert_eq!(plain(&Error::Busy), "device busy");
        assert_eq!(
            plain(&Error::from(TransferError::Disconnected)),
            "The Airspy was unplugged"
        );
    }

    /// The driver's own text starts with the C constant and its code.
    /// The text for the user has neither.
    #[test]
    fn no_driver_error_reads_with_the_c_constant_or_its_code() {
        for error in driver_errors() {
            let driver = error.to_string();
            assert!(driver.starts_with("AIRSPY_ERROR_"), "{driver}");
            assert!(driver.contains("(-"), "{driver}");
            let text = plain(&error);
            assert!(!text.is_empty(), "{error:?}");
            assert!(!text.contains("AIRSPY_ERROR_"), "{text}");
            assert!(!text.contains("(-"), "{text}");
        }
    }

    /// The shared error ends with the failure's own text, whatever the
    /// shared variant puts before it.
    #[test]
    fn the_shared_error_says_what_the_failure_says() {
        for failure in failures() {
            let own = failure.to_string();
            assert!(text(failure).ends_with(&own), "{own}");
        }
    }

    /// A failed bias-T request is no failed tune. Its error says what is
    /// known about antenna power: off only if an OFF request was
    /// acknowledged after the failure.
    #[test]
    fn a_failed_bias_request_says_what_is_known_about_antenna_power() {
        let known = |failure: Failure| match SourceError::from(failure) {
            SourceError::AntennaPower { state, .. } => Some(state),
            _ => None,
        };
        let on = |off| Failure::PowerOn {
            error: stalled(),
            off,
        };
        assert_eq!(known(on(Ok(()))), Some(PowerState::Off));
        assert_eq!(known(on(Err(stalled()))), Some(PowerState::Unknown));
        assert_eq!(
            known(Failure::PowerOff(stalled())),
            Some(PowerState::Unknown)
        );
        // A tune that the receiver refuses is still a failed tune.
        let tune = Failure::Refused {
            request: Request::direct(TUNED_HZ),
            error: stalled(),
        };
        assert!(matches!(
            SourceError::from(tune),
            SourceError::TuneFailed(_)
        ));
    }

    #[test]
    fn no_failure_names_a_driver_call_or_ends_with_a_full_stop() {
        let calls = [
            "set_sample_type",
            "select_samplerate",
            "start_rx",
            "rate index",
        ];
        for failure in failures() {
            let text = text(failure);
            assert!(!calls.iter().any(|call| text.contains(call)), "{text}");
            assert!(!text.contains("AIRSPY_ERROR_"), "{text}");
            assert!(!text.ends_with('.') && !text.contains(".."), "{text}");
        }
    }

    /// The opens go to the USB bus, and the driver refuses a sample type
    /// only on a handle that is receiving. No test on the simulated radio
    /// reaches these, so their texts are stated here.
    /// `tests/simulated/texts.rs` has every other one.
    #[test]
    fn failures_that_the_simulated_radio_cannot_produce_read_plainly() {
        assert_eq!(
            text(Failure::Select {
                serial: SERIAL,
                error: SelectionError::NoMatch,
            }),
            "device open failed: Airspy 0123456789ABCDEF is not connected. Plug it in or choose \
             another unit"
        );
        assert_eq!(
            text(Failure::Configure {
                step: Step::SampleType,
                error: Error::Busy,
            }),
            "device open failed: Could not set the sample format: device busy"
        );
    }

    /// The search for units opens nothing, and its failure does not say
    /// that an open failed.
    #[test]
    fn a_failed_unit_scan_is_not_reported_as_an_open_failure() {
        let unplugged = ScanError(Error::from(TransferError::Disconnected));
        assert_eq!(unplugged.to_string(), "The Airspy was unplugged");
        assert_eq!(ScanError(stalled()).to_string(), STALL);
    }

    /// A release reports why reception had ended, then antenna power, then
    /// the receiver, each only if there is something to say.
    #[test]
    fn a_release_lists_the_cause_then_power_then_the_receiver() {
        let power = "Airspy bias-T OFF unconfirmed after retry";
        let warning = "Antenna power may still be on";
        let release = |cause: Option<&str>, power, rx| {
            let unreleased = Unreleased::of(power, rx).expect("something failed");
            text(Failure::Release {
                cause: cause.map(str::to_owned),
                unreleased,
            })
        };
        let rx = || Err("receiver OFF unconfirmed".to_owned());
        assert_eq!(
            release(None, Err(stalled()), Ok(())),
            format!("read failed: {power} ({STALL}). {warning}")
        );
        assert_eq!(
            release(None, Ok(()), rx()),
            "read failed: Airspy RX shutdown failed (receiver OFF unconfirmed)"
        );
        assert_eq!(
            release(Some("Airspy RX ended. unplugged"), Err(stalled()), rx()),
            format!(
                "read failed: Airspy RX ended. unplugged. {power} ({STALL}). {warning}. Airspy \
                 RX shutdown failed (receiver OFF unconfirmed)"
            )
        );
        assert!(Unreleased::of(Ok(()), Ok(())).is_none());
    }
}
