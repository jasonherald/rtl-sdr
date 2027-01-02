//! Changes of a setting while a source plays, and with none open.
use super::*;
use crate::messages::AgcType;
use tracing::Level;

const SETTING: &str = "source setting";

fn setting(session: &mut Session, command: UiToDsp) -> LogLine {
    let line = only(session.lines(command, SETTING));
    assert_eq!(
        (line.level, line.target.as_str()),
        (Level::DEBUG, diag::SOURCE)
    );
    line
}

#[test]
fn a_setting_logs_the_value_requested_and_the_value_acknowledged() {
    let mut session = Session::playing(SourceType::RtlSdr);
    let line = setting(&mut session, rate_request(1, 2_400_000.0));
    assert_fields(
        &line,
        &[
            ("source", Some("rtl_sdr")),
            ("setting", Some("sample_rate_hz")),
            ("requested", Some("2400000.0")),
            ("in_force", Some("2500000.0")),
            ("outcome", Some("accepted")),
            ("took_ms", Some("7")),
        ],
    );
    let line = setting(&mut session, UiToDsp::SetDecimation(4));
    assert_fields(
        &line,
        &[
            ("setting", Some("decimation")),
            ("requested", Some("4")),
            ("in_force", Some("4")),
            ("outcome", Some("accepted")),
        ],
    );
}

#[test]
fn each_setting_of_the_tuner_has_one_line() {
    let rows: [(UiToDsp, &str, &str); 7] = [
        (UiToDsp::SetGain(20.7), "gain_db", "20.7"),
        (UiToDsp::SetGainByIndex(3), "gain_index", "3"),
        (UiToDsp::SetAgc(true), "tuner_agc", "true"),
        (UiToDsp::SetRtlAgc(true), "rtl_agc", "true"),
        (UiToDsp::SetPpmCorrection(-2), "ppm", "-2"),
        (UiToDsp::SetOffsetTuning(true), "offset_tuning", "true"),
        (UiToDsp::SetDirectSampling(2), "direct_sampling", "2"),
    ];
    let mut session = Session::playing(SourceType::RtlSdr);
    for (command, name, requested) in rows {
        let line = setting(&mut session, command);
        assert_fields(
            &line,
            &[
                ("setting", Some(name)),
                ("requested", Some(requested)),
                ("outcome", Some("accepted")),
                ("took_ms", Some("7")),
            ],
        );
    }
}

/// Only a receiver on USB answers. What the others make of a gain has its
/// own word.
#[test]
fn the_outcome_says_who_answered() {
    let rows = [
        (SourceType::RtlSdr, "accepted"),
        (SourceType::RtlTcp, "sent"),
        (SourceType::Network, "ignored"),
        (SourceType::File, "ignored"),
    ];
    for (kind, outcome) in rows {
        let mut stopped = Session::stopped(kind);
        let line = setting(&mut stopped, UiToDsp::SetGain(20.0));
        assert_eq!(line.field("outcome"), Some("stored"), "{kind:?}");
        assert_eq!(line.field("in_force"), None, "{kind:?}");
        let mut playing = Session::playing(kind);
        let line = setting(&mut playing, UiToDsp::SetGain(20.0));
        assert_eq!(line.field("outcome"), Some(outcome), "{kind:?}");
    }
}

#[test]
fn a_refused_setting_has_its_line_before_the_warning() {
    let refusal: Make = || SourceError::Gain {
        state: GainState::Unknown,
        cause: "stalled".into(),
    };
    for command in [UiToDsp::SetGain(20.0), rate_request(1, 2_400_000.0)] {
        let mut session = Session::playing(SourceType::RtlSdr);
        FAILS.set(Some((Call::Change, refusal)));
        let ((), lines) = capture(DIAGNOSTIC, || session.command(command));
        assert_eq!(lines[0].message, SETTING);
        assert_eq!(lines[0].field("outcome"), Some("refused"));
        assert_eq!(lines[1].level, Level::WARN, "{lines:?}");
    }
}

#[test]
fn an_airspy_gain_edit_says_the_whole_profile_in_force() {
    let edit = |edit| UiToDsp::SetAirspyGain {
        id: GainEditId(1),
        edit,
    };
    let mut session = Session::playing(SourceType::Airspy);
    let line = setting(&mut session, edit(GainEdit::Step(9)));
    assert_fields(
        &line,
        &[
            ("setting", Some("gain_step")),
            ("requested", Some("9")),
            ("in_force", Some("step 9, agc software")),
            ("outcome", Some("accepted")),
        ],
    );
    let line = setting(&mut session, edit(GainEdit::Agc(AgcType::Hardware)));
    assert_eq!(line.field("in_force"), Some("step 9, agc hardware"));
    FAILS.set(Some((Call::Change, || SourceError::NotRunning)));
    let line = setting(&mut session, edit(GainEdit::Step(3)));
    assert_fields(&line, &[("outcome", Some("refused")), ("in_force", None)]);
    let line = setting(&mut session, edit(GainEdit::Step(3)));
    assert_eq!(line.field("outcome"), Some("reopen_required"));

    let mut session = Session::stopped(SourceType::Airspy);
    let line = setting(&mut session, edit(GainEdit::Step(9)));
    assert_fields(&line, &[("outcome", Some("stored")), ("in_force", None)]);
}

/// The bias-T request for the receiver that the switch names now.
fn bias_request(session: &Session, enabled: bool) -> impl Fn() -> UiToDsp + use<> {
    let events = drain(&session.rx).into_iter().rev();
    let receiver = events.into_iter().find_map(|event| match event {
        DspToUi::BiasTeeStatus(status) => Some(status),
        _ => None,
    });
    let receiver = receiver.expect("the switch names the receiver");
    move || UiToDsp::SetBiasTee {
        receiver: receiver.clone(),
        enabled,
    }
}

#[test]
fn antenna_power_has_a_line_with_what_is_known_of_it() {
    let mut session = Session::playing(SourceType::RtlSdr);
    let request = bias_request(&session, true);
    let line = setting(&mut session, request());
    assert_fields(
        &line,
        &[
            ("setting", Some("bias_tee")),
            ("requested", Some("true")),
            ("in_force", Some("true")),
            ("outcome", Some("accepted")),
        ],
    );
    session.command(UiToDsp::Stop);
    session.command(UiToDsp::Start);
    let line = setting(&mut session, request());
    assert_fields(
        &line,
        &[("in_force", None), ("outcome", Some("receiver_changed"))],
    );
}

/// Power that is as requested does not make a failed request a success.
#[test]
fn a_failed_antenna_power_request_is_never_accepted() {
    let confirmed_off: Make = || SourceError::AntennaPower {
        state: sdr_types::PowerState::Off,
        cause: "stalled".into(),
    };
    let rows = [
        (SourceType::Airspy, confirmed_off, "refused", Some("false")),
        (SourceType::Airspy, stalled as Make, "unconfirmed", None),
        (SourceType::RtlSdr, stalled, "unconfirmed", None),
    ];
    for (kind, make, outcome, in_force) in rows {
        let mut session = Session::playing(kind);
        let request = bias_request(&session, false);
        FAILS.set(Some((Call::Change, make)));
        let line = setting(&mut session, request());
        assert_fields(&line, &[("outcome", Some(outcome)), ("in_force", in_force)]);
    }
}

/// An idle Airspy keeps the choice for the next open, if it is a named one.
#[test]
fn an_antenna_power_request_with_no_airspy_open_is_stored_or_refused() {
    for (unit, outcome) in [
        (AirspyUnit::Serial(std::num::NonZeroU64::MIN), "stored"),
        (AirspyUnit::FirstAvailable, "refused"),
    ] {
        let mut session = Session::stopped(SourceType::Airspy);
        session.command(UiToDsp::SetAirspyUnit(unit));
        let request = bias_request(&session, false);
        let line = setting(&mut session, request());
        assert_eq!(line.field("outcome"), Some(outcome), "{unit:?}");
        assert_eq!(line.field("in_force"), None, "{unit:?}");
    }
}

/// After an error the source still names the old rate. It is in force only
/// if nothing was sent, or if the adapter has put it back.
#[test]
fn a_refused_rate_names_the_rate_in_force_only_if_the_error_proves_it() {
    let invalid: Make = || SourceError::InvalidParameter("no such rate".into());
    let rate: Make = || SourceError::SampleRate {
        cause: "stalled".into(),
    };
    let not_restored: Make = || SourceError::TuneRestoreFailed {
        tune: "stalled".into(),
        restore: "stalled".into(),
    };
    let known = Some("2500000.0");
    let rows = [
        (SourceType::RtlSdr, invalid, known),
        (SourceType::Airspy, invalid, known),
        (SourceType::Airspy, rate, known),
        (SourceType::RtlSdr, rate, None),
        (SourceType::Airspy, not_restored, None),
        (SourceType::RtlSdr, unplugged, None),
    ];
    for (kind, make, in_force) in rows {
        let mut session = Session::playing(kind);
        FAILS.set(Some((Call::Change, make)));
        let line = setting(&mut session, rate_request(1, 2_400_000.0));
        assert_fields(
            &line,
            &[("outcome", Some("refused")), ("in_force", in_force)],
        );
    }
}

/// A server does not say what it made of the rate. A raw stream has no
/// tuner: its samples are only taken to have that rate.
#[test]
fn a_rate_that_no_receiver_acknowledged_is_not_accepted() {
    for (kind, outcome, in_force) in [
        (SourceType::RtlTcp, "sent", None),
        (SourceType::Network, "ignored", Some("2500000.0")),
    ] {
        let mut session = Session::playing(kind);
        let line = setting(&mut session, rate_request(1, 2_400_000.0));
        assert_fields(&line, &[("outcome", Some(outcome)), ("in_force", in_force)]);
    }
}

/// The app itself refuses these, so the receiver took no time.
#[test]
fn a_value_that_is_not_possible_has_a_refused_line_with_the_cause() {
    let rows = [
        (rate_request(1, -1.0), "sample_rate_hz", "-1.0"),
        (UiToDsp::SetGainByIndex(9), "gain_index", "9"),
        (UiToDsp::SetDirectSampling(7), "direct_sampling", "7"),
    ];
    for (command, name, requested) in rows {
        let mut session = Session::playing(SourceType::RtlSdr);
        let line = setting(&mut session, command);
        assert_fields(
            &line,
            &[
                ("setting", Some(name)),
                ("requested", Some(requested)),
                ("in_force", None),
                ("outcome", Some("refused")),
                ("took_ms", Some("0")),
            ],
        );
        assert!(line.field("cause").is_some(), "{line:?}");
    }
}

#[test]
fn a_tune_says_how_long_the_receiver_took() {
    let mut session = Session::playing(SourceType::RtlSdr);
    let line = only(session.lines(tune_request(101_000_000.0), "DSP_APPLIED"));
    assert_eq!(line.field("took_ms"), Some("7"));
    let line = only(session.lines(
        UiToDsp::SetConverterOffset(125_000_000.0),
        "set converter offset",
    ));
    assert_fields(
        &line,
        &[
            ("offset_hz", Some("125000000.0")),
            ("outcome", Some("accepted")),
            ("took_ms", Some("7")),
        ],
    );
}

/// The reply of these has the error, but no line had it.
#[test]
fn a_live_tune_has_a_line_with_the_cause_of_a_refusal() {
    let tune = || UiToDsp::TryWefaxTune {
        id: 1,
        freq_hz: 8_000_000,
    };
    let mut session = Session::playing(SourceType::RtlTcp);
    let line = setting(&mut session, tune());
    assert_fields(
        &line,
        &[
            ("setting", Some("center_hz")),
            ("requested", Some("8000000.0")),
            ("in_force", None),
            ("outcome", Some("sent")),
            ("cause", None),
        ],
    );
    session.command(UiToDsp::Stop);
    let line = setting(&mut session, tune());
    assert_fields(&line, &[("in_force", None), ("outcome", Some("refused"))]);
    assert!(line.field("cause").is_some());
}

#[test]
fn nothing_is_computed_for_a_log_line_when_debug_is_off() {
    let mut session = Session::playing(SourceType::RtlSdr);
    let reads = |session: &mut Session, filter| {
        let before = CLOCK_READS.get();
        capture(filter, || session.command(UiToDsp::SetGain(20.0)));
        CLOCK_READS.get() - before
    };
    assert_eq!(reads(&mut session, "info"), 0);
    assert_eq!(reads(&mut session, DIAGNOSTIC), 2);
}

/// What stands before the host can be a name and a password.
#[test]
fn the_network_address_is_logged_without_credentials() {
    let mut session = Session::stopped(SourceType::RtlTcp);
    let command = UiToDsp::SetNetworkConfig {
        hostname: "jo:secret@radio.local".into(),
        port: 1234,
        protocol: sdr_types::Protocol::TcpClient,
    };
    let ((), lines) = capture("debug", || session.command(command));
    let line = only(
        lines
            .into_iter()
            .filter(|line| line.message == "set network config")
            .collect(),
    );
    assert_eq!(line.field("hostname"), Some("radio.local"));
}
