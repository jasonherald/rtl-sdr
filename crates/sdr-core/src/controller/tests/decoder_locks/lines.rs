//! The log lines of both locks: what each one moved, and why it let go.
use super::*;
use crate::acars_output::{AcarsOutputs, tests::make_msg};
use crate::controller::activity_log;
use crate::controller::tests::source_lines::{assert_fields, lines, only};
use tracing::Level;

const FULL_RATE: &str = "10000000";
const LOW_RATE: &str = "2500000";

fn whole(hz: f64) -> String {
    format!("{hz:.0}")
}

#[test]
fn an_acars_lock_says_what_it_moved_and_its_release_what_it_put_back() {
    let (mut state, tx, _rx) = r2_playing();
    european(&mut state, &tx);
    let user = whole(state.center_freq);
    let engaged = only(lines("ACARS engaged", || {
        handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(true));
    }));
    let band = whole(AcarsRegion::Europe.center_hz());
    assert_eq!(engaged.level, Level::INFO);
    assert_fields(
        &engaged,
        &[
            ("reason", None),
            ("rate_hz", Some(LOW_RATE)),
            ("center_hz", Some(&band)),
            ("offset_hz", Some("0")),
            ("decimation", Some("1")),
            ("from_rate_hz", Some(FULL_RATE)),
            ("from_center_hz", Some(&user)),
            ("from_offset_hz", Some("0")),
            ("from_decimation", Some("8")),
        ],
    );
    let released = only(lines("ACARS disengaged", || {
        handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(false));
    }));
    assert_eq!(released.level, Level::INFO);
    assert_fields(
        &released,
        &[
            ("reason", Some("command")),
            ("rate_hz", Some(FULL_RATE)),
            ("center_hz", Some(&user)),
            ("decimation", Some("8")),
            ("from_rate_hz", Some(LOW_RATE)),
            ("from_center_hz", Some(&band)),
            ("from_decimation", Some("1")),
        ],
    );
}

#[test]
fn an_orbcomm_lock_says_that_it_moved_the_decimation() {
    let (mut state, tx, _rx) = r2_playing();
    let engaged = only(lines("Orbcomm engaged", || {
        handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(true));
    }));
    assert_fields(
        &engaged,
        &[
            ("rate_hz", Some(FULL_RATE)),
            ("decimation", Some("1")),
            ("from_rate_hz", Some(FULL_RATE)),
            ("from_decimation", Some("8")),
        ],
    );
    let released = only(lines("Orbcomm disengaged", || {
        handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(false));
    }));
    assert_fields(
        &released,
        &[
            ("reason", Some("command")),
            ("decimation", Some("8")),
            ("from_decimation", Some("1")),
        ],
    );
}

/// What ends the lock when nobody switched the decoder off. An IQ recording
/// makes the switch leave the release of ACARS to the stop of the source.
#[test]
fn a_release_names_the_stop_or_the_switch_that_caused_it() {
    let dir = tempfile::tempdir().unwrap();
    for (decoder, released) in [
        (UiToDsp::SetAcarsEnabled as fn(bool) -> UiToDsp, "ACARS dis"),
        (UiToDsp::SetOrbcommEnabled, "Orbcomm dis"),
    ] {
        for (plays, records, switches, reason) in [
            (true, false, false, "source_stopped"),
            (true, false, true, "source_switch"),
            (true, true, true, "source_switch"),
            (false, false, true, "source_switch"),
        ] {
            let (mut state, tx, _rx) = if plays {
                r2_playing()
            } else {
                stopped(|_| Box::new(r2()))
            };
            handle_command(&mut state, &tx, decoder(true));
            if records {
                let path = dir.path().join("iq.wav");
                handle_command(&mut state, &tx, UiToDsp::StartIqRecording(path));
                assert!(state.recording.iq_writer.is_some());
            }
            assert_eq!(state.running, plays);
            let end = if switches {
                select_source(2, SourceType::RtlSdr)
            } else {
                UiToDsp::Stop
            };
            let line = only(lines(released, || handle_command(&mut state, &tx, end)));
            assert_eq!(line.field("reason"), Some(reason), "{line:?}");
        }
    }
}

/// Neither the user's tuning nor, in the second and third case, the lock
/// can be set. The bank goes all the same, and its counts are told.
#[test]
fn a_release_that_fails_still_tells_what_was_counted() {
    let beside_airband: fn(f64) -> bool = |hz| !AIRBAND_HZ.contains(&hz);
    let all: fn(f64) -> bool = |_| true;
    for (refuses, end, reason) in [
        (beside_airband, UiToDsp::Stop, "source_stopped"),
        (all, UiToDsp::Stop, "source_stopped"),
        (all, UiToDsp::SetAcarsEnabled(false), "command"),
    ] {
        let (mut state, tx, _rx) = r2_playing();
        handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(true));
        assert!(state.acars.bank.is_some());
        state.source = Some(Box::new(Stuck {
            radio: r2(),
            refuses,
        }));
        state.acars.outputs = AcarsOutputs::with_capacity_for_test(0);
        let line = only(lines("decoder summary", || {
            activity_log::tick(&mut state);
            state.acars.outputs.try_send(make_msg(0));
            handle_command(&mut state, &tx, end);
        }));
        assert!(state.acars.bank.is_none());
        assert_fields(
            &line,
            &[
                ("decoder", Some("acars")),
                ("messages", Some("0")),
                ("outputs_dropped", Some("1")),
                ("reason", Some(reason)),
            ],
        );
    }
}

/// Every stop of the source runs the release of both decoders.
#[test]
fn a_stop_without_a_lock_releases_none() {
    let (mut state, tx, _rx) = r2_playing();
    let stop = || handle_command(&mut state, &tx, UiToDsp::Stop);
    let mut all = lines("", stop);
    all.retain(|line| line.message.contains("disengaged"));
    assert!(all.is_empty(), "{all:?}");
}

#[test]
fn play_under_an_acars_lock_says_that_it_was_set_again() {
    let (mut state, tx, _rx) = stopped(|_| Box::new(r2()));
    european(&mut state, &tx);
    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(true));
    let line = only(lines("lock set again", || {
        handle_command(&mut state, &tx, UiToDsp::Start);
    }));
    assert_eq!(line.level, Level::DEBUG);
    assert_fields(
        &line,
        &[
            ("decoder", Some("acars")),
            ("rate_hz", Some(LOW_RATE)),
            ("center_hz", Some(&whole(AcarsRegion::Europe.center_hz()))),
            ("decimation", Some("1")),
        ],
    );
    assert_ne!(line.field("from_decimation"), Some("1"), "{line:?}");
}
