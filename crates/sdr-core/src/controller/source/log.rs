//! The life of the source, in the log: when it opened and with what, which
//! settings it took, and why it closed.
//!
//! In the order of a session:
//!
//! - `source opened` (info): the values in effect. `failed to start source`
//!   (error) and `source switch failed` (warning) are the same step, failed.
//! - `source setting`: one change of a setting, once its answer is known. The
//!   error of a refused one is in the warning after it. A tune by hand has
//!   the older lines `DSP_APPLY_REQUEST` and `DSP_APPLIED` (info), and the
//!   converter offset has `set converter offset` (info).
//! - `source restarted`: the app replaced its `rtl_tcp` client within the
//!   session, because the user retried or took control.
//! - `source closed` (info): the end of the session, with its `reason`.
//!
//! Two adapters add lines from their own threads, which have no `source`:
//!
//! - `rtl_tcp connected`, `rtl_tcp connection ended`, and the warning
//!   `rtl_tcp connect failed`. See `rtl_tcp/log.rs` of `sdr-source-network`.
//!   The client reconnects by itself within one
//!   session of the engine. `retry_in_ms` is the wait before it tries again,
//!   and is absent if it does not. The reason `stopped` is a stop by this
//!   app, and `lost` is none. The older line `server closed connection` can
//!   come with both: a stop closes the same socket.
//! - `USB stream gap`, of an RTL-SDR, if samples may be missing. See
//!   `stream/log.rs` of `sdr-source-rtlsdr`.
//!
//! An Airspy adds `previous setting restored`, after a change that it
//! refused had already stopped its stream.
//!
//! The `reason` of `source closed`:
//!
//! - `stop_command`: Stop, by the user or by the UI for them. At the end of
//!   a satellite pass the UI says so in a line of its own, just before.
//! - `app_quit`: the app ends.
//! - `disconnect_command`: Disconnect, for an `rtl_tcp` server.
//! - `source_switch`: another kind of source was chosen. The app opens it at
//!   once, with the same reason in its `source opened`.
//! - `end_of_file`: a recording was played to its end.
//! - `read_failed`, `change_failed`: not planned. The stream ended, or a
//!   tune or a setting left none that can be used.
//! - `reconnect_failed`: a retry by the user closed the old `rtl_tcp` client
//!   and could not start the new one.
//! - `acars_failed`: the receiver took neither the tuning of the ACARS lock
//!   nor the one from before it.
//!
//! What the values are:
//!
//! - `connection_lost` is there if the receiver was found unplugged, also
//!   when only the stop after a command found it.
//! - `open_ms`, `stop_ms` and `took_ms` are how long the controller waited.
//!   It processes no samples in that time. `played_ms` is from the open to
//!   the close. An `rtl_tcp` source is open before it is connected.
//! - `setting` names the value with its unit. `requested` is what was asked
//!   for, and `in_force` is what holds after the answer, where the engine
//!   can know it: a receiver can round a rate, but an RTL-SDR does not say
//!   which gain it chose. After an error it is there only if the error
//!   proves it.
//! - `outcome` is `accepted` by the receiver, or by the engine for its own
//!   decimation. It is `stored` for the next open if none is open, and
//!   `ignored` by a source without a tuner. Such a source still has a rate:
//!   `in_force` is the one that its samples are taken to have. It is `sent` for an `rtl_tcp`
//!   server, which never answers: without a connection, the client sends the
//!   value with the next one. It is `refused` if anything went wrong, or if
//!   the engine did not send the value because it is not possible, and
//!   `reopen_required` while an Airspy waits for the next Play. Bias-T can
//!   also be `unconfirmed`, if the request failed and nobody knows whether
//!   the antenna has power, and `receiver_changed` if the switch was for
//!   another receiver.
//! - `gain_db`, `gain_index`, `gain_step` and the other settings of `source
//!   opened` are those that the engine has sent. A warning before the line
//!   names one that the receiver did not take. An `rtl_tcp` server gets only
//!   the rate and the frequency at the open, so it has no others here.

use std::time::Instant;

use sdr_types::SourceError;
use sdr_types::diag;
use tracing::Value;

use super::open::requested_rate_hz;
use super::{DspState, SourceType, bias};
use crate::controller::health::Gain;
use crate::controller::scanner::log::shared::millis;

/// Why a source is opened: the `reason` of its line.
pub(in crate::controller) const PLAY: &str = "play";
pub(in crate::controller) const SOURCE_SWITCH: &str = "source_switch";

/// The outcome of a setting.
pub(in crate::controller) const ACCEPTED: &str = "accepted";
pub(in crate::controller) const STORED: &str = "stored";
pub(in crate::controller) const REFUSED: &str = "refused";
pub(in crate::controller) const REOPEN_REQUIRED: &str = "reopen_required";
const SENT: &str = "sent";
const IGNORED: &str = "ignored";

/// Why a source closed. Each caller of a stop has to say it, so that a fault
/// cannot look like a stop by the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::controller) enum Ended {
    StopCommand,
    AppQuit,
    DisconnectCommand,
    SourceSwitch,
    EndOfFile,
    ReadFailed,
    ChangeFailed,
    ReconnectFailed,
    AcarsFailed,
}

impl Ended {
    fn name(self) -> &'static str {
        match self {
            Self::StopCommand => "stop_command",
            Self::AppQuit => "app_quit",
            Self::DisconnectCommand => "disconnect_command",
            Self::SourceSwitch => SOURCE_SWITCH,
            Self::EndOfFile => "end_of_file",
            Self::ReadFailed => "read_failed",
            Self::ChangeFailed => "change_failed",
            Self::ReconnectFailed => "reconnect_failed",
            Self::AcarsFailed => "acars_failed",
        }
    }
}

/// What was asked for, before the open replaces it with what it got.
#[derive(Clone, Copy)]
struct Opening {
    reason: &'static str,
    since: Instant,
    rate_hz: f64,
}

/// The times of the session, for its lines.
#[derive(Default)]
pub(in crate::controller) struct Session {
    opening: Option<Opening>,
    opened: Option<Instant>,
}

/// Call before a source is opened.
pub(super) fn opening(state: &mut DspState, reason: &'static str) {
    state.session = Session {
        opening: Some(Opening {
            reason,
            since: (state.clock)(),
            rate_hz: requested_rate_hz(state),
        }),
        opened: None,
    };
}

/// Call once the source is in use.
pub(super) fn opened(state: &mut DspState) {
    let now = (state.clock)();
    let opening = state.session.opening.take();
    state.session.opened = Some(now);
    let kind = state.source_type;
    let rtl = kind == SourceType::RtlSdr;
    // An `rtl_tcp` server is not sent the saved gain and the like.
    let local = rtl || kind == SourceType::Airspy;
    let tuner = local || kind == SourceType::RtlTcp;
    let gain = if local {
        Gain::of(state)
    } else {
        Gain::default()
    };
    tracing::info!(
        source = name(state),
        reason = opening.map(|opening| opening.reason),
        sample_rate = state.sample_rate,
        requested_rate_hz = opening.map(|opening| opening.rate_hz),
        decimation = state.frontend.decim_ratio(),
        center_freq = state.center_freq,
        converter_offset_hz = tuner.then_some(state.converter_offset_hz),
        gain_mode = gain.mode,
        gain_db = gain.db,
        gain_index = gain.index,
        gain_step = gain.step,
        rtl_agc = rtl.then_some(state.rtl.agc_enabled),
        ppm = rtl.then_some(state.rtl.ppm_correction),
        direct_sampling = rtl.then_some(state.rtl.direct_sampling_mode),
        offset_tuning = rtl.then_some(state.rtl.offset_tuning_enabled),
        bias_tee = local.then(|| bias::antenna_power(state)).flatten(),
        open_ms = opening.map(|opening| millis(now, opening.since)),
        "source opened"
    );
}

/// Call when Play has failed to open a source.
pub(super) fn start_failed(state: &DspState, error: &str) {
    tracing::error!(
        source = name(state),
        requested_rate_hz = asked_rate_hz(state),
        connection_lost = connection_lost(state),
        open_ms = open_ms(state),
        "failed to start source: {error}"
    );
}

/// Call when the source that was switched to has failed to open.
pub(super) fn switch_failed(state: &DspState, error: &str) {
    tracing::warn!(
        source = name(state),
        requested_rate_hz = asked_rate_hz(state),
        connection_lost = connection_lost(state),
        open_ms = open_ms(state),
        "source switch failed: {error}"
    );
}

/// Call once the source is closed. `stopping` is when its stop began, and
/// `stopped` when it returned. There is no line if no source was in use, as
/// on a second Disconnect.
pub(in crate::controller) fn closed(
    state: &mut DspState,
    reason: Ended,
    stopping: Instant,
    stopped: Instant,
) {
    let Some(opened) = std::mem::take(&mut state.session).opened else {
        return;
    };
    tracing::info!(
        source = name(state),
        reason = reason.name(),
        connection_lost = connection_lost(state),
        played_ms = millis(stopping, opened),
        stop_ms = millis(stopped, stopping),
        "source closed"
    );
}

/// Call when a new `rtl_tcp` client has replaced the old one.
pub(super) fn restarted(state: &DspState, asked: Option<Instant>, take_control: bool) {
    let Some(asked) = asked else {
        return;
    };
    tracing::debug!(
        target: diag::SOURCE,
        source = name(state),
        reason = if take_control { "take_control" } else { "retry" },
        took_ms = millis((state.clock)(), asked),
        "source restarted"
    );
}

/// Call for a value that the engine refuses by itself. Nothing was sent.
pub(super) fn impossible(
    state: &DspState,
    name: &'static str,
    requested: &dyn Value,
    cause: &dyn Value,
) {
    let line = Setting {
        name,
        requested,
        in_force: None,
        outcome: REFUSED,
        cause: Some(cause),
    };
    answered(state, ask(state), &line);
}

/// The time before a request, if somebody listens for its line.
pub(in crate::controller) fn ask(state: &DspState) -> Option<Instant> {
    tracing::enabled!(target: diag::SOURCE, tracing::Level::DEBUG).then(state.clock)
}

/// What a `source setting` line says.
pub(in crate::controller) struct Setting<'a> {
    pub name: &'static str,
    pub requested: &'a dyn Value,
    /// `None` where the engine cannot know it.
    pub in_force: Option<&'a dyn Value>,
    pub outcome: &'static str,
    /// For a refusal that has no warning.
    pub cause: Option<&'a dyn Value>,
}

/// Call with the answer to a request. `asked` is from before it.
pub(in crate::controller) fn answered(
    state: &DspState,
    asked: Option<Instant>,
    line: &Setting<'_>,
) {
    let Some(asked) = asked else {
        return;
    };
    tracing::debug!(
        target: diag::SOURCE,
        source = name(state),
        setting = line.name,
        requested = line.requested,
        in_force = line.in_force,
        outcome = line.outcome,
        cause = line.cause,
        took_ms = millis((state.clock)(), asked),
        "source setting"
    );
}

/// The outcome of a request to the tuner. `None` if no source is open.
pub(super) fn tuner_outcome(
    source_type: SourceType,
    answer: Option<&Result<(), SourceError>>,
) -> &'static str {
    match (answer, source_type) {
        (None, _) => STORED,
        (Some(Err(_)), _) => REFUSED,
        (Some(Ok(())), SourceType::RtlSdr | SourceType::Airspy) => ACCEPTED,
        (Some(Ok(())), SourceType::RtlTcp) => SENT,
        (Some(Ok(())), SourceType::Network | SourceType::File) => IGNORED,
    }
}

fn name(state: &DspState) -> &'static str {
    match state.source_type {
        SourceType::RtlSdr => "rtl_sdr",
        SourceType::Airspy => "airspy",
        SourceType::RtlTcp => "rtl_tcp",
        SourceType::Network => "network",
        SourceType::File => "file",
    }
}

/// Only an unplugged receiver is told to the user as a lost connection.
fn connection_lost(state: &DspState) -> Option<bool> {
    bias::lost_told(state).then_some(true)
}

fn asked_rate_hz(state: &DspState) -> Option<f64> {
    state.session.opening.map(|opening| opening.rate_hz)
}

fn open_ms(state: &DspState) -> Option<u64> {
    let opening = state.session.opening;
    opening.map(|opening| millis((state.clock)(), opening.since))
}
