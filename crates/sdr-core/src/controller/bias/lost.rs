//! What the user reads when the receiver is no longer connected (#1057).

use super::{Power, antenna_power, receiver_label};
use crate::controller::source::Ended;
use crate::controller::{DspState, DspToUi, SourceType, mpsc, stop_source};
use crate::messages::AirspyUnit;
use sdr_types::SourceError;

/// A board on a self-powered hub keeps its power and its GPIO state when
/// the host side is unplugged. On any other the power went with the cable.
const POWER_CLAUSE: &str = "Antenna power stays on only if the receiver still has power.";

/// The message for a lost connection to the receiver in use, worded while
/// the session that knows its antenna power still exists.
pub(in crate::controller) struct Lost {
    text: String,
    /// Antenna power was on, or nobody knows.
    powered: bool,
}

impl Lost {
    /// For the receiver in use, or for the idle one that the bias-T switch
    /// asked and got no answer from.
    pub fn of(state: &DspState) -> Self {
        let open = state.source.is_some();
        let power = if open { antenna_power(state) } else { None };
        Self::worded(state, state.bias.rtl_target.as_deref(), power)
    }

    /// While the receiver is still opening, no request has an answer that
    /// the controller knows of, so antenna power is unknown. The serial of
    /// an RTL-SDR is that of the session before until [`super::opened`].
    pub fn in_start(state: &DspState) -> Self {
        Self::worded(state, None, None)
    }

    /// For a receiver that has started and is not in use yet. The start of
    /// an Airspy had the requested antenna power acknowledged. An RTL-SDR
    /// gets its first request later, and its GPIO can be on from before.
    pub fn after_start(state: &DspState) -> Self {
        if state.source_type == SourceType::RtlSdr {
            return Self::in_start(state);
        }
        Self::worded(state, None, antenna_power(state))
    }

    fn worded(state: &DspState, rtl_serial: Option<&str>, power: Option<bool>) -> Self {
        let receiver = match (state.source_type, rtl_serial) {
            (SourceType::Airspy, _) if names_a_unit(state) => receiver_label(state),
            (SourceType::Airspy, _) => "the Airspy".to_owned(),
            (SourceType::RtlSdr, Some(serial)) => format!("RTL-SDR {serial}"),
            (SourceType::RtlSdr, None) => "the RTL-SDR".to_owned(),
            _ => "the receiver".to_owned(),
        };
        let powered = power != Some(false);
        let mut text = format!("The connection to {receiver} was lost.");
        if powered {
            text = format!("{text} {POWER_CLAUSE}");
        }
        Self { text, powered }
    }
}

fn names_a_unit(state: &DspState) -> bool {
    let unit = state.bias.live_unit.unwrap_or(state.airspy.unit);
    matches!(unit, AirspyUnit::Serial(_))
}

impl Power {
    /// Tell the user, once for each session: the read, the command and the
    /// stop that follows can all find the receiver gone. If antenna power
    /// may be on, the message stays until it is dismissed, and through quit.
    pub fn report_lost(&mut self, tx: &mpsc::Sender<DspToUi>, lost: Lost) {
        if std::mem::replace(&mut self.lost_reported, true) {
            return;
        }
        if lost.powered {
            self.warn(tx, lost.text);
        } else {
            tracing::error!(message = %lost.text);
            let _ = tx.send(DspToUi::ReceiverFailed(lost.text));
        }
    }
}

/// A new session begins: a lost connection is news again.
pub(in crate::controller) fn opening(state: &mut DspState) {
    state.bias.lost_reported = false;
}

/// Whether the user has read that this session lost its receiver. What
/// fails after that has the same cause, and no text of its own.
pub(in crate::controller) fn lost_told(state: &DspState) -> bool {
    state.bias.lost_reported
}

/// Report a lost connection if that is what `error` says, and return
/// whether it is. Call it before the source is stopped, which forgets the
/// receiver.
pub(in crate::controller) fn report_if_lost(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    error: &SourceError,
) -> bool {
    if !matches!(error, SourceError::Disconnected { .. }) {
        return false;
    }
    let lost = Lost::of(state);
    state.bias.report_lost(tx, lost);
    true
}

/// Stop the source after a request that ended its stream. Returns whether
/// the user has read that the connection is lost: `error` can say so, and
/// so can the stop, which may be the first to find out.
pub(in crate::controller) fn stop_after(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    error: &SourceError,
) -> bool {
    report_if_lost(state, tx, error);
    stop_source(state, tx, Ended::ChangeFailed);
    lost_told(state)
}
