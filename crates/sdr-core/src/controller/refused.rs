//! The one log line for a command that the engine refuses by itself:
//! `command refused`, with the `command` as [`super::UiToDsp`] names it and
//! the `reason`. It is a warning, or a debug line where the user is told
//! nothing or the UI shows it as an answer.
//!
//! Three kinds of refusal have lines of their own: a setting of the source,
//! `source setting`; a cluster scan or a Range Search, `scan not started`; and
//! a value that the radio cannot take, a warning that names it.
//!
//! The `reason`:
//!
//! - `acars_lock`, `orbcomm_lock`: the decoder holds the receiver.
//! - `iq_recording`: the file has one rate from its start to its end.
//! - `scanner_running`, `range_search`: a scan has the receiver.
//! - `satellite_pass`, `no_satellite_pass`: a scheduled pass has the
//!   receiver, or the one that the command belongs to is over.
//! - `receiver_in_use`: one of the last three, for a WEFAX tune.
//! - `already_running`, `not_running`: the command needs the other.
//! - `source_unsuitable`: the kind of source cannot do it.
//! - `value_invalid`: the saved rates are no rates.
//! - `not_possible`: `cause` says why.

use std::fmt::Display;

use sdr_types::diag;

pub(super) const ACARS_LOCK: &str = "acars_lock";
pub(super) const ORBCOMM_LOCK: &str = "orbcomm_lock";
pub(super) const IQ_RECORDING: &str = "iq_recording";
pub(super) const SCANNER_RUNNING: &str = "scanner_running";
pub(super) const RANGE_SEARCH: &str = "range_search";
pub(super) const SATELLITE_PASS: &str = "satellite_pass";
pub(super) const NO_SATELLITE_PASS: &str = "no_satellite_pass";
pub(super) const RECEIVER_IN_USE: &str = "receiver_in_use";
pub(super) const ALREADY_RUNNING: &str = "already_running";
pub(super) const NOT_RUNNING: &str = "not_running";
pub(super) const SOURCE_UNSUITABLE: &str = "source_unsuitable";
pub(super) const VALUE_INVALID: &str = "value_invalid";
const NOT_POSSIBLE: &str = "not_possible";

/// The command was refused, and the log says so at the default level.
pub(super) fn warn(command: &str, reason: &'static str) {
    tracing::warn!(target: diag::COMMAND, command, reason, "command refused");
}

/// Like [`warn`], for a refusal whose reason is an error of the plan.
pub(super) fn warn_cause(command: &str, cause: &dyn Display) {
    tracing::warn!(
        target: diag::COMMAND,
        command,
        reason = NOT_POSSIBLE,
        cause = %cause,
        "command refused"
    );
}

/// The command was refused, and only the diagnostic log says so.
pub(super) fn debug(command: &str, reason: &'static str) {
    tracing::debug!(target: diag::COMMAND, command, reason, "command refused");
}
