//! The log lines of the sequential scanner, from blocks of a simulated
//! receiver through the real controller. The clock is that of the samples.
use super::*;
use crate::controller::scanner::log::MAX_STATE_LINES;
use crate::controller::tests::recording_acars::RecordingSource;
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::af_chain::CtcssMode;
use sdr_types::diag;
use sdr_types::log_capture::{LogLine, capture};
use std::cell::RefCell;
use std::sync::OnceLock;

mod edits;
mod limits;

const DIAGNOSTIC: &str = "info,diag=debug";
/// The names of the two channels, as the lines have them.
const FIRST: &str = "146025000";
const SECOND: &str = "145975000";
/// The settle time and the dwell in milliseconds, and how long the first
/// visit is, which settles.
const QUIET_VISIT: &str = "130";
const SETTLING_MS: &str = "600";

thread_local! {
    static SAMPLES: RefCell<Option<Arc<AtomicUsize>>> = const { RefCell::new(None) };
}

/// The time of the samples that were read.
fn clock() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    let read = SAMPLES.with_borrow(|samples| {
        samples
            .as_ref()
            .map_or(0, |cursor| cursor.load(Ordering::Relaxed))
    });
    *START.get_or_init(Instant::now) + Duration::from_secs_f64(read as f64 / SCAN_RATE)
}

/// Two channels in range of an Airspy, with the clock of the samples.
fn two_channels() -> Scan {
    on_sample_clock(Scan::start(SourceType::Airspy, BLOCK))
}

fn on_sample_clock(mut scan: Scan) -> Scan {
    SAMPLES.set(Some(scan.cursor.clone()));
    scan.rig.state.clock = clock;
    scan
}

/// A scan that knows its channels, and a log that knows the visit.
fn warm(scan: Scan) -> Scan {
    capture(DIAGNOSTIC, || scan.warm()).0
}

/// The scanner's lines while `run` runs.
fn logged(run: impl FnOnce()) -> Vec<LogLine> {
    let ((), mut lines) = capture(DIAGNOSTIC, run);
    lines.retain(|line| line.target == diag::SCAN);
    lines
}

/// The message of each line, with the values of `names` that it has.
fn told(lines: &[LogLine], names: &[&str]) -> Vec<String> {
    let text = |line: &LogLine| {
        let values = names.iter().filter_map(|name| line.field(name));
        let words: Vec<_> = std::iter::once(&*line.message).chain(values).collect();
        words.join(" ")
    };
    lines.iter().map(text).collect()
}

fn only(lines: Vec<LogLine>, message: &str) -> Vec<LogLine> {
    let of_kind = |line: &LogLine| line.message == message;
    lines.into_iter().filter(of_kind).collect()
}

/// Whole lines. Levels vary with the noise, so only their names are kept.
fn whole(lines: &[LogLine]) -> Vec<String> {
    let text = |line: &LogLine| {
        let mut words = vec![line.message.clone()];
        for (name, value) in &line.fields {
            let level = name.ends_with("_db");
            assert!(!level || value.parse::<f64>().unwrap().is_finite());
            words.push(if level {
                format!("{name}=#")
            } else {
                format!("{name}={value}")
            });
        }
        words.join(" ")
    };
    lines.iter().map(text).collect()
}

fn number(line: &LogLine, name: &str) -> f64 {
    line.field(name).unwrap().parse().unwrap()
}

/// One scan with all that can happen to it on two channels.
#[test]
fn every_scanner_state_change_is_logged_with_its_reason() {
    let mut scan = two_channels();
    let lines = logged(|| {
        scan.scan();
        scan.rotate(SETTLING_VISIT);
        scan.transmit(OFFSET, replay::Modulation::Steady(VOICE_HZ), 1);
        scan.read_until(150, |scan| scan.state() == ScannerState::Hanging);
        scan.transmit(OFFSET, replay::Modulation::Steady(VOICE_HZ), 1);
        scan.leave_channel(150);
        scan.leave_channel(SHORTEST_VISIT);
        scan.lock_out(OFFSET);
        scan.lock_out(-OFFSET);
        scan.rig
            .command(UiToDsp::UnlockScannerChannel(bookmark(OFFSET).key));
        scan.rig
            .command(UiToDsp::UpdateScannerChannels(vec![bookmark(-OFFSET)]));
        // Still locked out, so nothing changes.
        scan.rig
            .command(UiToDsp::UpdateScannerChannels(vec![bookmark(-OFFSET)]));
        scan.rig
            .command(UiToDsp::UpdateScannerChannels(vec![bookmark(OFFSET)]));
        scan.rig.command(UiToDsp::SetScannerEnabled(false));
        scan.rig.command(UiToDsp::SetScannerEnabled(false));
    });
    let names = ["freq_hz", "state", "reason", "channels", "locked_out"];
    assert_eq!(
        told(&lines, &names),
        [
            "scan started enabled 2 0",
            &format!("visit {FIRST} dwell_over"),
            &format!("visit {SECOND} dwell_over"),
            "rotation",
            &format!("state {FIRST} listening open_on_arrival"),
            &format!("state {FIRST} hanging carrier_ended"),
            &format!("state {FIRST} listening reply"),
            &format!("state {FIRST} hanging carrier_ended"),
            &format!("visit {FIRST} hang_over"),
            &format!("visit {SECOND} dwell_over"),
            "rotation",
            &format!("visit {FIRST} locked_out"),
            &format!("visit {SECOND} locked_out"),
            "scan stopped no_channel 2 2",
            "scan started unlocked 2 1",
            &format!("visit {FIRST} channels_changed"),
            "scan stopped no_channel 1 1",
            "scan started channels_added 1 0",
            &format!("visit {FIRST} switched_off"),
            "scan stopped switched_off 1 0",
        ]
    );
}

#[test]
fn a_visit_says_how_long_it_was_and_where_its_level_came_from() {
    let mut scan = two_channels();
    let lines = logged(|| {
        scan.scan();
        scan.rotate(SETTLING_VISIT);
        scan.rotate(SHORTEST_VISIT);
        scan.leave_channel(SHORTEST_VISIT);
    });
    let visits = only(lines, "visit");
    let visit = |freq_hz, visit_ms, squelch| {
        format!(
            "visit freq_hz={freq_hz} visit_ms={visit_ms} reason=dwell_over \
             squelch={squelch} noise_floor_db=# gate_opened=false"
        )
    };
    assert_eq!(
        whole(&visits),
        [
            visit(FIRST, SETTLING_MS, "settled"),
            visit(SECOND, SETTLING_MS, "settled"),
            visit(FIRST, QUIET_VISIT, "remembered"),
            visit(SECOND, QUIET_VISIT, "remembered"),
            visit(FIRST, QUIET_VISIT, "remembered"),
        ]
    );
    let known = f64::from(scan.level_db(OFFSET).unwrap());
    let level = number(&visits[4], "noise_floor_db");
    assert!((level - known).abs() < 0.01, "{level} and {known}");
}

#[test]
fn a_visit_with_another_squelch_says_which() {
    for (auto, manual, squelch) in [(false, true, "manual"), (false, false, "off")] {
        let mut scan = two_channels();
        scan.rig.command(UiToDsp::SetAutoSquelch(auto));
        scan.rig.command(UiToDsp::SetSquelchEnabled(manual));
        let lines = logged(|| {
            scan.scan();
            scan.leave_channel(SHORTEST_VISIT);
        });
        let expected = format!(
            "visit freq_hz={FIRST} visit_ms={QUIET_VISIT} reason=dwell_over \
             squelch={squelch} gate_opened=false"
        );
        assert_eq!(whole(&only(lines, "visit")), [expected]);
    }
    // Left before it knew a level, so what it has is none.
    let mut scan = two_channels();
    let lines = logged(|| {
        scan.scan();
        scan.lock_out(OFFSET);
    });
    let expected = format!(
        "visit freq_hz={FIRST} visit_ms=0 reason=locked_out \
         squelch=unsettled gate_opened=false"
    );
    assert_eq!(whole(&only(lines, "visit")), [expected]);
}

#[test]
fn a_stop_says_what_it_measured_and_its_visit_that_it_stopped() {
    let mut scan = warm(two_channels());
    let lines = logged(|| {
        scan.transmit(OFFSET, replay::Modulation::Weak(WEAK_CALL), 1);
        scan.leave_channel(150);
    });
    let state = |state, reason| {
        format!(
            "state freq_hz={FIRST} state={state} reason={reason} measured_db=# \
             threshold_db=# noise_floor_db=# suppressed=0"
        )
    };
    let text = whole(&lines);
    let listening = state("listening", "open_on_arrival");
    assert_eq!(text[..2], [listening, state("hanging", "carrier_ended")]);
    assert!(
        text[2].ends_with(" gate_opened=true stopped=true"),
        "{text:?}"
    );
    assert!(number(&lines[2], "visit_ms") > 1_000.0, "{text:?}");
    let (stop, hang) = (&lines[0], &lines[1]);
    assert!(number(stop, "measured_db") > number(stop, "threshold_db"));
    assert!(number(hang, "measured_db") < number(hang, "threshold_db"));
    assert!(number(stop, "threshold_db") > number(stop, "noise_floor_db"));
}

/// The gate opens, and still there is no stop.
#[test]
fn a_carrier_without_its_tone_or_voice_says_why_there_was_no_stop() {
    let tone = ScannerChannel {
        ctcss: Some(CtcssMode::Tone(123.0)),
        ..bookmark(OFFSET)
    };
    let voice = ScannerChannel {
        voice_squelch: Some(VoiceSquelchMode::Syllabic { threshold: 0.15 }),
        ..bookmark(OFFSET)
    };
    for (channel, reason) in [(tone, "tone_not_confirmed"), (voice, "voice_not_confirmed")] {
        let mut scan = warm(two_channels());
        scan.transmit(OFFSET, replay::Modulation::Steady(VOICE_HZ), 60);
        let channels = vec![channel, bookmark(-OFFSET)];
        let mut lines = logged(|| {
            start_scan(&mut scan.rig, Mode::Sequential, channels);
            scan.leave_channel(400);
        });
        // The change of the list has a line, and ends the visit before.
        lines.drain(..2);
        let names = ["freq_hz", "reason", "gate_opened", "stopped"];
        let expected = format!("visit {FIRST} {reason} true");
        assert_eq!(told(&lines, &names), [expected]);
    }
}

#[test]
fn a_hop_that_fails_is_logged_at_once_and_its_visit_has_no_level() {
    let mut scan = warm(two_channels());
    scan.rig
        .reject
        .send(SourceError::TuneFailed("PLL unlocked".into()))
        .unwrap();
    let lines = logged(|| {
        scan.read_until(SHORTEST_VISIT, |scan| scan.rig.state.scan.retune_failed);
        scan.read_until(SHORTEST_VISIT, |scan| !scan.rig.state.scan.retune_failed);
    });
    let text = whole(&lines);
    assert!(text[0].starts_with(&format!("visit freq_hz={FIRST}")));
    assert_eq!(
        text[1..3],
        [
            format!("hop failed freq_hz={SECOND} reason=rejected"),
            format!("visit freq_hz={SECOND} visit_ms={QUIET_VISIT} reason=retune_failed"),
        ]
    );
}

#[test]
fn a_hop_that_loses_the_receiver_ends_the_scan_with_that_reason() {
    let lost = || SourceError::Disconnected {
        cause: "gone".into(),
    };
    let refused = || SourceError::NotRunning;
    let cases: [(fn() -> SourceError, _); 2] = [(lost, "unplugged"), (refused, "tune_lost")];
    for (error, reason) in cases {
        let mut scan = warm(two_channels());
        scan.rig.reject.send(error()).unwrap();
        let lines = logged(|| {
            scan.read_until(SHORTEST_VISIT, |scan| !scan.rig.state.running);
        });
        let names = ["freq_hz", "reason"];
        assert_eq!(
            told(&lines, &names),
            [
                format!("visit {FIRST} dwell_over"),
                format!("hop failed {SECOND} {reason}"),
                format!("visit {SECOND} {reason}"),
                format!("scan stopped {reason}"),
            ]
        );
    }
}

#[test]
fn a_scan_that_something_else_ends_says_what() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("call.wav");
    let recording = UiToDsp::StartAudioRecording(wav);
    for (command, reason) in [
        (recording, "recording"),
        (UiToDsp::TrySatelliteTune(137_900_000.0), "live_tune"),
        (UiToDsp::SetScannerEnabled(false), "switched_off"),
    ] {
        let mut scan = warm(two_channels());
        let lines = logged(|| scan.rig.command(command));
        let expected =
            format!("scan stopped scan=sequential reason={reason} channels=2 locked_out=0");
        assert_eq!(whole(&only(lines, "scan stopped")), [expected]);
        assert!(!scan.rig.state.scan.scanner.is_enabled());
    }
}

#[test]
fn a_rotation_has_its_time_and_its_visits_with_the_priority_checks() {
    const CHANNELS: i32 = 9;
    let mut scan = warm(on_sample_clock(Scan::start_wide(CHANNELS + 1)));
    let mut channels: Vec<_> = scan.channels.iter().map(|&at| bookmark(at)).collect();
    channels[9].priority = 1;
    let lines = logged(|| {
        start_scan(&mut scan.rig, Mode::Sequential, channels);
        // The new list ends the count of the rotation. Through the next one,
        // and the one after it.
        for _ in 0..2 {
            scan.read_until(2_000, |scan| scan.center() == hz(8 * SPACING));
            scan.leave_channel(SETTLING_VISIT);
        }
        scan.transmit(3 * SPACING, replay::Modulation::Steady(VOICE_HZ), 1);
        scan.read_until(2_000, |scan| scan.center() == hz(8 * SPACING));
        scan.leave_channel(SETTLING_VISIT);
    });
    let checks = lines
        .iter()
        .filter(|line| line.field("priority_check").is_some());
    let checked: Vec<_> = checks.map(|line| line.field("freq_hz").unwrap()).collect();
    assert!(!checked.is_empty() && checked.iter().all(|hz| *hz == "155000000"));
    let rotations = only(lines.clone(), "rotation");
    let last = rotations.last().unwrap();
    let of_last = lines.iter().rposition(|line| line == last).unwrap();
    let start = lines[..of_last]
        .iter()
        .rposition(|line| line.message == "rotation")
        .unwrap();
    let visits = only(lines[start..of_last].to_vec(), "visit");
    let time: f64 = visits.iter().map(|line| number(line, "visit_ms")).sum();
    assert_eq!(
        whole(std::slice::from_ref(last)),
        [format!(
            "rotation rotation_ms={time} visits={} priority_checks={} stops=1 suppressed=0",
            visits.len(),
            visits.len() - CHANNELS as usize,
        )]
    );
}

/// A pass that was cut short tells nothing about how long one takes.
#[test]
fn a_rotation_that_a_new_list_cuts_short_has_no_line() {
    const CHANNELS: i32 = 9; // enough for a rotation to take a second
    let mut scan = warm(on_sample_clock(Scan::start_wide(CHANNELS)));
    let list = |scan: &Scan, from| {
        let channels = scan.channels[from..].iter();
        channels.map(|&offset| bookmark(offset)).collect()
    };
    let lines = logged(|| {
        scan.read_until(1_000, |scan| scan.center() == hz(4 * SPACING));
        // Without the channel in use.
        let shorter = list(&scan, 5);
        scan.rig.command(UiToDsp::UpdateScannerChannels(shorter));
        assert_eq!(scan.center(), hz(5 * SPACING));
        // To the start of the next pass.
        for _ in 5..CHANNELS {
            scan.leave_channel(SETTLING_VISIT);
        }
    });
    assert_eq!(scan.center(), hz(5 * SPACING));
    // Nor is there one that the limit has held back.
    let rotations = told(&only(lines, "rotation"), &["visits", "suppressed"]);
    assert_eq!(rotations, ["rotation 4 0"]);
}

/// Then there is no threshold, and the line has none.
#[test]
fn a_stop_that_is_taken_back_says_why() {
    let mut scan = warm(two_channels());
    let lines = logged(|| {
        assert!(scan.hears(replay::Modulation::Steady(VOICE_HZ)));
        scan.rig.state.radio.rearm_auto_squelch();
        scan.read_until(2, |scan| scan.state() == ScannerState::Dwelling);
    });
    let expected = format!(
        "state freq_hz={FIRST} state=dwelling reason=squelch_restarted \
         measured_db=# noise_floor_db=# suppressed=0"
    );
    assert_eq!(whole(&lines)[1..], [expected]);
}

/// The levels of `scan` are emptied by `run`, with this line.
#[track_caller]
fn assert_emptied(scan: &mut Scan, expected: &str, run: impl FnOnce(&mut Scan)) {
    let lines = logged(|| run(scan));
    let emptied = whole(&only(lines, "quiet levels emptied"));
    assert_eq!(emptied, [format!("quiet levels emptied {expected}")]);
}

#[test]
fn a_setting_that_empties_the_levels_is_named() {
    let changes: [(fn(&mut DspState), _); 6] = [
        (|state| state.sample_rate *= 2.0, "sample_rate"),
        (
            |state| state.converter_offset_hz = 120e6,
            "converter_offset",
        ),
        (|state| state.rtl.tuner_gain_index = Some(1), "gain"),
        (|state| state.gain.airspy.step += 1, "gain"),
        (|state| state.rtl.agc_enabled = true, "rtl_agc"),
        (
            |state| state.conditioning.dc_blocking = false,
            "dc_blocking",
        ),
    ];
    for (change, setting) in changes {
        let mut scan = warm(two_channels());
        let expected = format!("reason=setting_changed setting={setting} levels=2 scanning=true");
        assert_emptied(&mut scan, &expected, |scan| {
            scan.rig.command(UiToDsp::SetVolume(0.5));
            change(&mut scan.rig.state);
            scan.rig.command(UiToDsp::SetVolume(0.5));
            // Nothing is left to empty.
            change(&mut scan.rig.state);
            scan.rig.command(UiToDsp::SetVolume(0.5));
        });
    }
    let mut scan = warm(two_channels());
    let expected = "reason=setting_changed setting=decimation levels=2 scanning=true";
    assert_emptied(&mut scan, expected, |scan| {
        scan.rig.command(UiToDsp::SetDecimation(1));
    });
}

#[test]
fn a_new_source_or_connection_and_a_louder_background_empty_the_levels_with_a_line() {
    let mut scan = warm(two_channels());
    scan.rig.state.source_factory = Some(|_| Box::<RecordingSource>::default());
    let expected = "reason=source_opened levels=2 scanning=true";
    assert_emptied(&mut scan, expected, |scan| {
        scan.rig.command(UiToDsp::Stop);
        scan.rig.command(UiToDsp::Start);
    });

    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut scan = Scan::start(SourceType::RtlTcp, BLOCK).warm();
    scan.rig.state.network.host = "127.0.0.1".into();
    scan.rig.state.network.port = server.local_addr().unwrap().port();
    let expected = "reason=reconnected levels=2 scanning=true";
    assert_emptied(&mut scan, expected, |scan| {
        scan.rig.command(UiToDsp::RetryRtlTcpNow);
    });
    scan.rig.command(UiToDsp::Stop);

    let mut scan = Scan::start_wide(5).warm();
    let expected = "reason=background_rose freq_hz=146000000 levels=4 scanning=true";
    assert_emptied(&mut scan, expected, |scan| {
        scan.drift(200);
        scan.leave_channel(STATIC_VISIT);
    });
}
