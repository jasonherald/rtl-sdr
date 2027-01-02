//! The one log line of each command that the engine refuses by itself.
use super::*;
use crate::acars_airband_lock::AcarsRegion;
use crate::controller::tests::source_lines::{lines, only};
use tracing::Level;

const REFUSED: &str = "command refused";

/// Something that has the receiver.
type Hold = fn(&mut DspState, &mpsc::Sender<DspToUi>);

fn nothing(_: &mut DspState, _: &mpsc::Sender<DspToUi>) {}
fn acars(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) {
    handle_command(state, tx, UiToDsp::SetAcarsEnabled(true));
}
fn orbcomm(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) {
    handle_command(state, tx, UiToDsp::SetOrbcommEnabled(true));
}
fn scanner(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) {
    handle_command(state, tx, UiToDsp::SetScannerEnabled(true));
}
fn pass(state: &mut DspState, _: &mpsc::Sender<DspToUi>) {
    state.wefax.handoff = Some(WefaxHandoff::Tuned);
}
fn stopped(state: &mut DspState, _: &mpsc::Sender<DspToUi>) {
    state.running = false;
    state.source = None;
}
fn file(state: &mut DspState, _: &mpsc::Sender<DspToUi>) {
    state.source_type = SourceType::File;
}

/// Runs `command` while `hold` has the receiver, and checks its only line.
fn check(hold: Hold, command: UiToDsp, name: &str, reason: &str, level: Level) {
    let (mut state, tx, _rx) = playing();
    hold(&mut state, &tx);
    let line = only(lines(REFUSED, || handle_command(&mut state, &tx, command)));
    assert_eq!(line.field("command"), Some(name), "{line:?}");
    assert_eq!(line.field("reason"), Some(reason), "{line:?}");
    assert_eq!(line.level, level, "{line:?}");
}

#[test]
fn a_decoder_lock_names_each_command_that_it_refuses() {
    let mode = || UiToDsp::SetDemodMode(sdr_types::DemodMode::Am);
    for (command, name) in [
        (tune_request(100_000_000.0), "Tune"),
        (mode(), "SetDemodMode"),
        (rate_request(1, 2_400_000.0), "SetSampleRate"),
        (UiToDsp::SetDecimation(4), "SetDecimation"),
        (UiToDsp::SetVfoOffset(1_000.0), "SetVfoOffset"),
        (
            UiToDsp::SetAcarsRegion(AcarsRegion::Europe),
            "SetAcarsRegion",
        ),
        (UiToDsp::SetScannerEnabled(true), "SetScannerEnabled"),
        (UiToDsp::SetOrbcommEnabled(true), "SetOrbcommEnabled"),
    ] {
        check(acars, command, name, "acars_lock", Level::WARN);
    }
    for (command, name) in [
        (mode(), "SetDemodMode"),
        (rate_request(1, 2_400_000.0), "SetSampleRate"),
        (UiToDsp::SetDecimation(4), "SetDecimation"),
        (UiToDsp::SetScannerEnabled(true), "SetScannerEnabled"),
        (UiToDsp::SetAcarsEnabled(true), "SetAcarsEnabled"),
    ] {
        check(orbcomm, command, name, "orbcomm_lock", Level::WARN);
    }
}

#[test]
fn a_scan_or_a_pass_refuses_both_decoders() {
    for (command, name) in [
        (
            UiToDsp::SetAcarsEnabled as fn(bool) -> UiToDsp,
            "SetAcarsEnabled",
        ),
        (UiToDsp::SetOrbcommEnabled, "SetOrbcommEnabled"),
    ] {
        check(scanner, command(true), name, "scanner_running", Level::WARN);
    }
    // ACARS said nothing here before, and Orbcomm warned.
    check(
        pass,
        UiToDsp::SetAcarsEnabled(true),
        "SetAcarsEnabled",
        "satellite_pass",
        Level::DEBUG,
    );
    check(
        pass,
        UiToDsp::SetOrbcommEnabled(true),
        "SetOrbcommEnabled",
        "satellite_pass",
        Level::WARN,
    );
}

#[test]
fn a_command_that_comes_at_the_wrong_time_says_what_it_needed() {
    let iq = UiToDsp::StartIqRecording("unused.wav".into());
    check(
        nothing,
        UiToDsp::Start,
        "Start",
        "already_running",
        Level::WARN,
    );
    check(stopped, UiToDsp::Stop, "Stop", "not_running", Level::WARN);
    check(stopped, iq, "StartIqRecording", "not_running", Level::WARN);
}

/// The engine was silent about these. So they are no warnings.
#[test]
fn a_command_that_was_ignored_in_silence_has_a_line_in_the_diagnostic_log() {
    let quiet = |hold, command, name, reason| check(hold, command, name, reason, Level::DEBUG);
    let audio = UiToDsp::StartSatelliteAudioRecording("unused.wav".into());
    quiet(
        nothing,
        audio,
        "StartSatelliteAudioRecording",
        "no_satellite_pass",
    );
    let back = UiToDsp::RestoreSatelliteTune(100_000_000.0);
    quiet(nothing, back, "RestoreSatelliteTune", "no_satellite_pass");
    let holds: [(Hold, &str); 3] = [
        (scanner, "receiver_in_use"),
        (pass, "receiver_in_use"),
        (file, "source_unsuitable"),
    ];
    for (hold, reason) in holds {
        let freq_hz = 4_235_000;
        let tune = UiToDsp::TryWefaxTune { id: 1, freq_hz };
        quiet(hold, tune, "TryWefaxTune", reason);
    }
    let rates = |rtl_hz| UiToDsp::RestoreSampleRates {
        rtl_hz,
        airspy_hz: 1,
    };
    quiet(nothing, rates(2e6), "RestoreSampleRates", "already_running");
    quiet(stopped, rates(0.0), "RestoreSampleRates", "value_invalid");
    for (command, name) in [
        (UiToDsp::DisconnectRtlTcp, "DisconnectRtlTcp"),
        (UiToDsp::RetryRtlTcpNow, "RetryRtlTcpNow"),
        (UiToDsp::RetryRtlTcpWithTakeover, "RetryRtlTcpWithTakeover"),
    ] {
        quiet(nothing, command, name, "source_unsuitable");
    }
}

#[test]
fn a_retry_without_a_server_connection_says_so() {
    for (command, name) in [
        (UiToDsp::RetryRtlTcpNow, "RetryRtlTcpNow"),
        (UiToDsp::RetryRtlTcpWithTakeover, "RetryRtlTcpWithTakeover"),
    ] {
        let closed: Hold = |state, tx| {
            stopped(state, tx);
            state.source_type = SourceType::RtlTcp;
        };
        check(closed, command, name, "not_running", Level::DEBUG);
    }
}

#[test]
fn an_acars_lock_on_an_unsuitable_source_says_why() {
    let (mut state, tx, _rx) = playing();
    file(&mut state, &tx);
    let line = only(lines(REFUSED, || acars(&mut state, &tx)));
    assert_eq!(line.field("reason"), Some("not_possible"));
    let cause = line.field("cause").unwrap();
    assert!(cause.contains("local USB SDR source"), "{line:?}");
    assert_eq!(line.level, Level::WARN);
}

/// The file has one rate. What would change it waits for its end.
#[test]
fn an_iq_recording_refuses_what_would_change_its_rate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("iq.wav");
    for (locked, command, name) in [
        (false, rate_request(1, 2_400_000.0), "SetSampleRate"),
        (false, UiToDsp::SetAcarsEnabled(true), "SetAcarsEnabled"),
        (true, UiToDsp::SetAcarsEnabled(false), "SetAcarsEnabled"),
    ] {
        let (mut state, tx, _rx) = playing();
        if locked {
            acars(&mut state, &tx);
        }
        handle_command(&mut state, &tx, UiToDsp::StartIqRecording(path.clone()));
        let line = only(lines(REFUSED, || handle_command(&mut state, &tx, command)));
        assert_eq!(line.field("command"), Some(name), "{line:?}");
        assert_eq!(line.field("reason"), Some("iq_recording"), "{line:?}");
        assert_eq!(line.level, Level::WARN);
    }
}
