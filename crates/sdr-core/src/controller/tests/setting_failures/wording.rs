//! The whole text of a failed tune, start, converter offset, direct sampling
//! and decoder lock, for each request that can find the failure (#1057).
use super::*;
use sdr_types::PowerState;

const TUNE_CAUSE: &str = "107.000 MHz: endpoint stalled";
const NOT_RESTORED: &str = "107.000 MHz: endpoint stalled. The previous setting could not be \
                            restored (100.000 MHz: endpoint stalled)";
const START_CAUSE: &str = "Could not start reception: endpoint stalled";
const POWER_OFF: &str = "Airspy bias-T OFF unconfirmed after retry (endpoint stalled). Antenna \
                         power may still be on";

pub(super) fn refused_tune() -> SourceError {
    SourceError::TuneFailed(TUNE_CAUSE.into())
}

pub(super) fn lost_tune() -> SourceError {
    SourceError::TuneRestoreFailed {
        tune: refused_tune().to_string(),
        restore: "100.000 MHz: endpoint stalled".into(),
    }
}

fn failed_start() -> SourceError {
    SourceError::OpenFailed(START_CAUSE.into())
}

pub(super) fn failed_start_and_cleanup() -> SourceError {
    SourceError::StartCleanupFailed {
        start: START_CAUSE.into(),
        cleanup: POWER_OFF.into(),
    }
}

pub(super) fn power_at_start() -> SourceError {
    SourceError::AntennaPower {
        state: PowerState::Off,
        cause: "Airspy bias-T could not be enabled (endpoint stalled), bias-T switched off".into(),
    }
}

pub(super) fn wefax_tune(session: &mut Session) {
    let id = 1;
    let freq_hz = 4_235_000;
    session.command(UiToDsp::TryWefaxTune { id, freq_hz });
}

pub(super) fn satellite_tune(session: &mut Session) {
    session.command(UiToDsp::TrySatelliteTune(137_900_000.0));
}

pub(super) fn satellite_return(session: &mut Session) {
    session.state.wefax.handoff = Some(WefaxHandoff::Tuned);
    session.command(UiToDsp::RestoreSatelliteTune(4_235_000.0));
}

pub(super) fn converter(session: &mut Session) {
    session.command(UiToDsp::SetConverterOffset(120_000_000.0));
}

pub(super) fn restart(session: &mut Session) {
    session.command(UiToDsp::Stop);
    session.command(UiToDsp::Start);
}

/// The text of a new `rtl_tcp` client that refuses the converter offset.
pub(super) fn reconnect(take_control: bool) -> String {
    let mut session = Session::playing(SourceType::RtlTcp);
    session.state.converter_offset_hz = f64::NAN;
    session.command(if take_control {
        UiToDsp::RetryRtlTcpWithTakeover
    } else {
        UiToDsp::RetryRtlTcpNow
    });
    session.texts().concat()
}

#[test]
fn a_failed_rtl_tcp_reconnect_is_said_once() {
    const CAUSE: &str = "non-finite converter offset";
    assert_eq!(reconnect(false), format!("Retry failed: {CAUSE}"));
    assert_eq!(reconnect(true), format!("Take control failed: {CAUSE}"));
}

fn tune(session: &mut Session) {
    session.command(tune_request(107_000_000.0));
}

fn acars(session: &mut Session) {
    session.command(UiToDsp::SetAcarsEnabled(true));
}

type Command = fn(&mut Session);

/// The request to the receiver that fails, its error, what the user did,
/// and every text on the screen after it.
type Case = (SourceType, Call, Make, Command, Vec<String>);

fn assert_texts(cases: Vec<Case>) {
    let mut wrong = Vec::new();
    for (kind, call, make, request, expected) in cases {
        let mut session = Session::playing(kind);
        NEXT.set(Some((call, make)));
        request(&mut session);
        assert!(NEXT.get().is_none(), "{call:?} was not asked");
        let texts = session.texts();
        if texts != expected {
            wrong.push((texts, expected));
        }
    }
    assert!(wrong.is_empty(), "shown, expected: {wrong:#?}");
}

#[test]
fn a_failed_tune_is_said_once_whoever_asked_for_it() {
    const WEFAX: &str = "WEFAX scan stopped. Tune failed: ";
    let requests: [(SourceType, Command, &str, &str); 5] = [
        (SourceType::Airspy, tune, "Tune failed: ", ""),
        (SourceType::RtlSdr, tune, "Tune failed: ", ""),
        (
            SourceType::Airspy,
            satellite_tune,
            "Satellite tune failed: ",
            "",
        ),
        (SourceType::Airspy, wefax_tune, WEFAX, ""),
        (
            SourceType::Airspy,
            satellite_return,
            "Could not restore 4235000 Hz after the satellite pass: ",
            ". Playback stopped.",
        ),
    ];
    let failures: [(Make, &str); 2] = [(refused_tune, TUNE_CAUSE), (lost_tune, NOT_RESTORED)];
    let cases = requests.into_iter().flat_map(|(kind, request, lead, end)| {
        failures.map(|(make, cause)| {
            let text = format!("{lead}{cause}{end}");
            (kind, Call::Tune, make, request, vec![text])
        })
    });
    assert_texts(cases.collect());
}

/// The command is not the setting that failed, unless it names it.
#[test]
fn a_command_that_tunes_or_switches_the_input_says_its_failure_once() {
    let offset = "Converter offset: tune failed: ";
    let said = |lead: &str, cause: &str| vec![format!("{lead}{cause}")];
    let driver: Make = || SourceError::TuneFailed("USB error: Pipe error".into());
    assert_texts(vec![
        (
            SourceType::Airspy,
            Call::Tune,
            refused_tune,
            converter,
            said(offset, TUNE_CAUSE),
        ),
        (
            SourceType::Airspy,
            Call::Tune,
            lost_tune,
            converter,
            said(offset, NOT_RESTORED),
        ),
        (
            SourceType::RtlSdr,
            Call::Input,
            driver,
            |s| s.command(UiToDsp::SetDirectSampling(0)),
            said("Direct sampling failed: ", "USB error: Pipe error"),
        ),
        (
            SourceType::RtlSdr,
            Call::Input,
            driver,
            |s| s.command(UiToDsp::SetOffsetTuning(true)),
            said("Offset tuning failed: ", "USB error: Pipe error"),
        ),
    ]);
}

#[test]
fn a_failed_start_is_said_once_and_so_is_a_failed_release() {
    use Call::Start;
    use SourceType::{Airspy, RtlSdr};
    let started = |cause: &str| vec![format!("Start failed: {cause}")];
    let released = format!("Airspy 0000000000000001 shutdown failed. {POWER_OFF}");
    let both = [vec![released], started(START_CAUSE)].concat();
    let power = power_at_start().to_string();
    let switch: Command = |s| s.command(select_source(1, SourceType::Airspy));
    let switched = vec![format!("Source switch failed: {START_CAUSE}")];
    assert_texts(vec![
        (Airspy, Start, failed_start, restart, started(START_CAUSE)),
        (Airspy, Start, refused_tune, restart, started(TUNE_CAUSE)),
        (Airspy, Start, power_at_start, restart, started(&power)),
        (Airspy, Start, failed_start_and_cleanup, restart, both),
        (RtlSdr, Start, failed_start, switch, switched),
    ]);
}

/// Either request of the lock can fail. The text says which, and that it
/// was for ACARS.
#[test]
fn a_change_refused_to_the_acars_lock_names_acars_and_the_change() {
    use SourceType::Airspy;
    let rate = "ACARS: sample rate change failed: ";
    let tune = "ACARS: tune failed: ";
    let gone: Make = || SourceError::NotRunning;
    let said = |lead: &str, cause: &str| vec![format!("{lead}{cause}")];
    assert_texts(vec![
        (
            Airspy,
            Call::Rate,
            refused_rate,
            acars,
            said(rate, RATE_CAUSE),
        ),
        (Airspy, Call::Rate, gone, acars, said(rate, "not running")),
        (
            Airspy,
            Call::Tune,
            refused_tune,
            acars,
            said(tune, TUNE_CAUSE),
        ),
        (
            Airspy,
            Call::Tune,
            lost_tune,
            acars,
            said(tune, NOT_RESTORED),
        ),
    ]);
}

/// A setting that is refused before the receiver is opened.
#[test]
fn a_start_with_a_refused_setting_is_said_once() {
    let invalid: Make = || SourceError::InvalidParameter("not a value".into());
    for (call, text) in [
        (Call::Rate, "Start failed: not a value"),
        (Call::Tune, "Start failed: not a value"),
        (
            Call::Gain,
            "Start failed: Could not set the gain: not a value",
        ),
    ] {
        let mut session = Session::stopped(SourceType::Airspy);
        REFUSES_CLOSED.set(true);
        NEXT.set(Some((call, invalid)));
        session.command(UiToDsp::Start);
        REFUSES_CLOSED.set(false);
        assert_eq!(session.texts(), [text], "{call:?}");
        assert!(!session.state.running);
    }
}

#[test]
fn a_bias_request_without_a_running_receiver_says_so() {
    let gone: Make = || SourceError::NotRunning;
    let why = "The receiver is not running";
    let on: Command = |s| rendering::toggle_bias(s, true);
    let off: Command = |s| rendering::toggle_bias(s, false);
    let powered = "RTL-SDR unit-A may still be powered. Bias-T OFF unconfirmed.";
    let cases = [
        (on, format!("Bias-T change unconfirmed. {why}")),
        (off, format!("{powered} {why}")),
    ];
    let row = |(request, text)| (SourceType::RtlSdr, Call::Bias, gone, request, vec![text]);
    assert_texts(cases.map(row).into());
}
