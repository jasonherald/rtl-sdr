//! Open, restart and close.
use super::*;
use tracing::Level;

const OPENED: &str = "source opened";
const CLOSED: &str = "source closed";

#[test]
fn an_open_says_what_is_in_effect_and_how_long_it_took() {
    let mut session = Session::stopped(SourceType::RtlSdr);
    session.state.rates.configured = 2_400_000.0;
    session.state.rtl.ppm_correction = -3;
    session.state.rtl.tuner_gain_index = Some(4);
    session.state.rtl.direct_sampling_mode = 2;
    session.state.converter_offset_hz = 125_000_000.0;
    let line = only(session.lines(UiToDsp::Start, OPENED));
    assert_eq!(line.level, Level::INFO);
    let decimation = session.state.frontend.decim_ratio().to_string();
    assert_fields(
        &line,
        &[
            ("source", Some("rtl_sdr")),
            ("reason", Some("play")),
            ("sample_rate", Some("2500000.0")),
            ("requested_rate_hz", Some("2400000.0")),
            ("decimation", Some(&decimation)),
            ("center_freq", Some("100000000.0")),
            ("converter_offset_hz", Some("125000000.0")),
            ("gain_mode", Some("manual")),
            ("gain_index", Some("4")),
            ("gain_db", None),
            ("rtl_agc", Some("false")),
            ("ppm", Some("-3")),
            ("direct_sampling", Some("2")),
            ("offset_tuning", Some("false")),
            ("bias_tee", Some("false")),
        ],
    );
    // The receiver took the saved settings as well.
    let open_ms: u128 = line.field("open_ms").unwrap().parse().unwrap();
    assert!(open_ms >= OPEN.as_millis(), "{line:?}");
}

/// The open replaces the request with the rate that the unit has, also when
/// no Airspy was ever open.
#[test]
fn an_airspy_open_says_the_rate_requested_and_not_only_the_one_it_got() {
    for saved in [None, Some(3_000_000.0)] {
        let mut session = Session::stopped(SourceType::Airspy);
        session.state.rates.configured = 3_000_000.0;
        session.state.rates.airspy_hz = saved;
        let line = only(session.lines(UiToDsp::Start, OPENED));
        assert_fields(
            &line,
            &[
                ("requested_rate_hz", Some("3000000.0")),
                ("sample_rate", Some("2500000.0")),
            ],
        );
    }
}

/// Each kind of source has only the values that it was sent.
#[test]
fn an_open_has_no_values_that_the_source_does_not_take() {
    let rows = [
        (SourceType::Airspy, "airspy", [true, false, true]),
        (SourceType::RtlTcp, "rtl_tcp", [false, false, true]),
        (SourceType::Network, "network", [false; 3]),
        (SourceType::File, "file", [false; 3]),
    ];
    for (kind, name, has) in rows {
        let mut session = Session::stopped(kind);
        let line = only(session.lines(UiToDsp::Start, OPENED));
        assert_eq!(line.field("source"), Some(name));
        let found = ["gain_mode", "ppm", "converter_offset_hz"].map(|f| line.field(f).is_some());
        assert_eq!(found, has, "{line:?}");
    }
}

#[test]
fn a_failed_start_says_what_was_asked_for_and_how_long_it_took() {
    let rows: [(Make, Option<&str>); 2] = [(stalled, None), (unplugged, Some("true"))];
    for (make, lost) in rows {
        let mut session = Session::stopped(SourceType::RtlSdr);
        session.state.rates.configured = 2_400_000.0;
        FAILS.set(Some((Call::Start, make)));
        let line = only(session.lines(UiToDsp::Start, "failed to start source: "));
        assert_eq!(line.level, Level::ERROR);
        assert_fields(
            &line,
            &[
                ("source", Some("rtl_sdr")),
                ("requested_rate_hz", Some("2400000.0")),
                ("connection_lost", lost),
                ("open_ms", Some("40")),
            ],
        );
    }
}

/// The one line of a session of this kind that `end` ends.
fn assert_closes(kind: SourceType, reason: &str, lost: Option<&str>, end: fn(&mut Session)) {
    let mut session = Session::playing(kind);
    let line = only(lines(CLOSED, || end(&mut session)));
    assert_eq!(line.level, Level::INFO);
    assert_fields(
        &line,
        &[("reason", Some(reason)), ("connection_lost", lost)],
    );
    assert!(!session.state.running);
}

#[test]
fn a_planned_close_says_why() {
    assert_closes(SourceType::RtlSdr, "stop_command", None, |session| {
        session.command(UiToDsp::Stop);
    });
    assert_closes(SourceType::RtlTcp, "disconnect_command", None, |session| {
        session.command(UiToDsp::DisconnectRtlTcp);
    });
    assert_closes(SourceType::File, "end_of_file", None, |session| {
        ENDED.set(true);
        session.block();
    });
}

#[test]
fn a_close_that_was_not_planned_says_why() {
    const LOST: Option<&str> = Some("true");
    assert_closes(SourceType::RtlSdr, "read_failed", None, |session| {
        FAILS.set(Some((Call::Read, stalled)));
        session.block();
    });
    assert_closes(SourceType::RtlSdr, "read_failed", LOST, |session| {
        FAILS.set(Some((Call::Read, unplugged)));
        session.block();
    });
    assert_closes(SourceType::RtlSdr, "change_failed", LOST, |session| {
        FAILS.set(Some((Call::Change, unplugged)));
        session.command(UiToDsp::SetGain(20.0));
    });
    assert_closes(SourceType::RtlTcp, "reconnect_failed", None, |session| {
        session.state.source = None;
        session.block();
    });
}

#[test]
fn there_is_no_close_where_nothing_was_open() {
    let mut session = Session::playing(SourceType::RtlTcp);
    let mut closes = |command| session.lines(command, CLOSED).len();
    assert_eq!(closes(UiToDsp::DisconnectRtlTcp), 1);
    assert_eq!(closes(UiToDsp::DisconnectRtlTcp), 0);
    assert_eq!(closes(UiToDsp::Stop), 0);

    FAILS.set(Some((Call::Start, stalled)));
    assert_eq!(closes(UiToDsp::Start), 0);
    assert_eq!(closes(UiToDsp::DisconnectRtlTcp), 0);
}

#[test]
fn a_close_says_how_long_it_played_and_how_long_the_stop_took() {
    let mut session = Session::playing(SourceType::RtlSdr);
    wait(Duration::from_secs(5));
    let line = only(session.lines(UiToDsp::Stop, CLOSED));
    assert_fields(
        &line,
        &[
            ("source", Some("rtl_sdr")),
            ("played_ms", Some("5000")),
            ("stop_ms", Some("30")),
        ],
    );
}

/// One session ends and the next begins, each under its own name.
#[test]
fn a_source_switch_closes_one_source_and_opens_the_other() {
    let mut session = Session::playing(SourceType::RtlSdr);
    let switch = select_source(1, SourceType::Airspy);
    let lines = lines("source ", || session.command(switch));
    let told: Vec<_> = lines
        .iter()
        .map(|line| {
            let field = |name| line.field(name).unwrap();
            (line.message.as_str(), field("source"), field("reason"))
        })
        .collect();
    assert_eq!(
        told,
        [
            (CLOSED, "rtl_sdr", "source_switch"),
            (OPENED, "airspy", "source_switch")
        ]
    );
}

#[test]
fn a_failed_source_switch_names_the_source_that_did_not_open() {
    let mut session = Session::playing(SourceType::RtlSdr);
    FAILS.set(Some((Call::Start, stalled)));
    let switch = select_source(1, SourceType::Airspy);
    let line = only(session.lines(switch, "source switch failed: "));
    assert_eq!(line.level, Level::WARN);
    assert_fields(
        &line,
        &[("source", Some("airspy")), ("open_ms", Some("40"))],
    );
}

/// The end of the app is no stop by the user.
#[test]
fn the_end_of_the_app_says_so() {
    let mut session = Session::playing(SourceType::RtlSdr);
    let (_, commands) = mpsc::channel();
    let fft = SharedFftBuffer::new(session.state.frontend.fft_size());
    let lines = lines(CLOSED, || {
        run_controller(&mut session.state, &session.tx, &commands, &fft);
    });
    assert_eq!(only(lines).field("reason"), Some("app_quit"));
}

/// The client of the engine is the real one here, for a port that nobody
/// listens on. The session goes on, so no source is closed.
#[test]
fn a_new_rtl_tcp_client_is_a_restart_and_no_close() {
    let rows = [
        (UiToDsp::RetryRtlTcpNow, "retry"),
        (UiToDsp::RetryRtlTcpWithTakeover, "take_control"),
    ];
    for (command, reason) in rows {
        let mut session = Session::playing(SourceType::RtlTcp);
        session.state.network.host = "127.0.0.1".into();
        session.state.network.port = 0;
        let line = only(lines("source ", || session.command(command)));
        assert_eq!(
            (line.level, line.message.as_str()),
            (Level::DEBUG, "source restarted")
        );
        assert_fields(
            &line,
            &[
                ("source", Some("rtl_tcp")),
                ("reason", Some(reason)),
                ("took_ms", Some("30")),
            ],
        );
        session.command(UiToDsp::Stop);
    }
}

/// At `info` a session is quiet, and it has no line of a setting.
#[test]
fn a_session_at_info_has_no_new_line() {
    let ((), lines) = capture("info", || {
        let mut session = Session::playing(SourceType::RtlSdr);
        session.command(UiToDsp::SetGain(20.0));
        session.command(UiToDsp::SetPpmCorrection(2));
        session.command(UiToDsp::Stop);
    });
    let messages: Vec<_> = lines
        .iter()
        .filter(|line| line.target.starts_with("diag") || line.message.starts_with("source "))
        .map(|line| line.message.as_str())
        .collect();
    assert_eq!(messages, [OPENED, CLOSED]);
}
