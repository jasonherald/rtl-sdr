//! The log lines of a cluster scan, from blocks of a simulated receiver
//! through the real controller. Each block is 10 ms of the clock.
use super::scan_lines::{bytes, logged, number, only, told, whole};
use super::*;
use sdr_radio::af_chain::CtcssMode;
use sdr_types::log_capture::capture;
use std::cell::Cell;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

mod ends;
mod limits;
mod restarts;
mod search;
mod squelch_start;

/// The distance between two windows.
const STEP: i32 = 1_000_000;
/// The frequencies as the lines have them, and the centers of the windows.
const LOWER: &str = "145975000";
const UPPER: &str = "146025000";
const FIRST_CENTER: &str = "146000000";
const SECOND_CENTER: &str = "147000000";
const BLOCK: Duration = Duration::from_millis(10);
/// The settle time and the dwell, to a whole interval of the detector.
const QUIET_BLOCKS: usize = 14;
const QUIET_VISIT: &str = "140";
/// The blocks of a second, in which the limits count.
const SECOND: usize = 100;
/// Longer than any check takes.
const MAX_BLOCKS: usize = 200;

thread_local! {
    static NOW: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

fn clock() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now) + NOW.get()
}

fn rig() -> Rig {
    on_block_clock(Rig::new(None))
}

fn on_block_clock(mut rig: Rig) -> Rig {
    rig.state.clock = clock;
    rig
}

impl Rig {
    fn blocks(&mut self, input: Input, count: usize) {
        for _ in 0..count {
            NOW.set(NOW.get() + BLOCK);
            self.read(input);
        }
    }

    /// Reads until the scan has, or no longer has, an owner.
    fn until_owned(&mut self, input: Input, owned: bool) {
        for _ in 0..MAX_BLOCKS {
            self.blocks(input, 1);
            if self.state.transcription.owner.is_some() == owned {
                return;
            }
        }
        unreachable!("the owner did not change");
    }
}

/// Two channels in each of `windows` windows.
fn list(windows: i32) -> Vec<ScannerChannel> {
    let pair = |n| [bookmark(n * STEP - OFFSET), bookmark(n * STEP + OFFSET)];
    (0..windows).flat_map(pair).collect()
}

/// The lower channel may interrupt a call on the upper one. With a `tone`,
/// which no input has, its check always fails.
fn start_with_priority(rig: &mut Rig, tone: Option<CtcssMode>) {
    let mut channels = list(1);
    channels[0].priority = 1;
    channels[0].ctcss = tone;
    rig.command(UiToDsp::UpdateScannerChannels(channels));
    rig.command(UiToDsp::StartBookmarkCluster {
        source_id: rig.state.source_id,
        priority_interruption: true,
    });
}

/// A scan with all that can happen to it in two windows.
#[test]
fn every_change_of_a_cluster_scan_is_logged_with_its_reason() {
    let mut rig = rig();
    let mut channels = list(2);
    channels[1].hang_ms = 300;
    let lines = logged(|| {
        rig.bookmarks(channels);
        rig.until_owned(Input::Upper, true);
        rig.blocks(Input::Quiet, 3);
        // Past the limit of lines in a second.
        rig.blocks(Input::Upper, SECOND);
        // The other channel of the window calls before the hang is over.
        rig.until_owned(Input::Lower, false);
        rig.until_owned(Input::Lower, true);
        rig.until_owned(Input::Quiet, false);
        rig.blocks(Input::Quiet, QUIET_BLOCKS);
        rig.command(UiToDsp::SetScannerEnabled(false));
        rig.command(UiToDsp::SetScannerEnabled(false));
    });
    let names = ["center_hz", "freq_hz", "state", "reason", "stops"];
    assert_eq!(
        told(&lines, &names),
        [
            "scan started enabled",
            &format!("state {UPPER} listening opened"),
            &format!("state {UPPER} hanging carrier_ended"),
            &format!("state {UPPER} listening reply"),
            &format!("state {UPPER} hanging carrier_ended"),
            &format!("state {UPPER} searching hang_over"),
            &format!("state {LOWER} listening opened"),
            &format!("state {LOWER} hanging carrier_ended"),
            &format!("state {LOWER} searching hang_over"),
            // Two calls. The reply belongs to the first.
            &format!("visit {FIRST_CENTER} hang_over 2"),
            &format!("visit {SECOND_CENTER} dwell_over 0"),
            "rotation 2",
            &format!("visit {FIRST_CENTER} switched_off 0"),
            "scan stopped switched_off",
        ]
    );
    assert!(
        lines
            .iter()
            .all(|line| line.field("scan") == Some("cluster"))
    );
}

#[test]
fn the_start_and_the_stop_say_what_is_scanned_and_with_which_squelch() {
    type Setup = fn(&mut Rig);
    let modes: [(Setup, _); 3] = [
        (|_| {}, "manual"),
        (|rig| rig.command(UiToDsp::SetAutoSquelch(true)), "auto"),
        (|rig| rig.state.radio.set_squelch_enabled(false), "off"),
    ];
    for (setup, mode) in modes {
        let mut rig = rig();
        setup(&mut rig);
        rig.command(UiToDsp::UpdateScannerChannels(list(2)));
        rig.command(UiToDsp::LockoutScannerChannel(bookmark(OFFSET).key));
        let lines = logged(|| {
            rig.bookmarks(list(2));
            rig.command(UiToDsp::SetScannerEnabled(false));
        });
        let scan = |what, reason| {
            format!(
                "{what} scan=cluster reason={reason} channels=4 locked_out=1 windows=2 \
                 span_hz=160000 mode={mode}"
            )
        };
        let text = whole(&lines);
        assert_eq!(text[0], scan("scan started", "enabled"));
        assert_eq!(text[2], scan("scan stopped", "switched_off"));
    }
}

#[test]
fn a_visit_has_its_time_and_the_visits_of_a_rotation_add_up() {
    let mut rig = rig();
    let lines = logged(|| {
        rig.bookmarks(list(3));
        rig.blocks(Input::Quiet, 3 * QUIET_BLOCKS);
    });
    let quiet = |center_hz| {
        format!(
            "visit scan=cluster center_hz={center_hz} visit_ms={QUIET_VISIT} reason=dwell_over \
             channels=2 stops=0 failed_checks=0"
        )
    };
    assert_eq!(
        whole(&lines)[1..],
        [
            quiet(FIRST_CENTER),
            quiet(SECOND_CENTER),
            quiet("148000000"),
            "rotation scan=cluster rotation_ms=420 visits=3 priority_checks=0 stops=0 \
             suppressed=0"
                .into(),
        ]
    );
}

/// The levels are those of the channel that the line names, and of the
/// block that made the change.
#[test]
fn a_stop_says_what_it_measured_and_its_visit_that_it_stopped() {
    let mut rig = rig();
    let lines = logged(|| {
        rig.bookmarks(list(2));
        rig.until_owned(Input::Upper, true);
        rig.until_owned(Input::Quiet, false);
    });
    let state = |state, reason| {
        format!(
            "state scan=cluster freq_hz={UPPER} state={state} reason={reason} measured_db=# \
             threshold_db=# suppressed=0"
        )
    };
    assert_eq!(
        whole(&lines[1..4]),
        [
            state("listening", "opened"),
            state("hanging", "carrier_ended"),
            state("searching", "hang_over"),
        ]
    );
    let gate = f64::from(GATE_DB);
    for line in &lines[1..4] {
        assert!((number(line, "threshold_db") - gate).abs() < 0.01);
        let open = line.field("state") == Some("listening");
        assert_eq!(number(line, "measured_db") > gate, open);
    }
    let visit = &whole(&lines)[4];
    assert!(
        visit.ends_with("reason=hang_over channels=2 stops=1 failed_checks=0"),
        "{visit}"
    );
}

#[test]
fn a_scan_with_auto_squelch_also_says_the_quiet_level() {
    let mut rig = rig();
    rig.command(UiToDsp::SetAutoSquelch(true));
    let lines = logged(|| {
        rig.bookmarks(list(1));
        rig.blocks(Input::Upper, MAX_BLOCKS);
    });
    let [state] = &only(lines, "state")[..] else {
        unreachable!("one call");
    };
    assert_eq!(state.field("state"), Some("listening"));
    assert!(state.field("noise_floor_db").is_some());
}

/// The spectrum has a carrier, and still there is no stop.
#[test]
fn a_carrier_without_its_tone_says_why_there_was_no_stop() {
    let mut rig = rig();
    let mut channels = list(2);
    channels[1].ctcss = Some(CtcssMode::Tone(123.0));
    let lines = logged(|| {
        rig.bookmarks(channels);
        for _ in 0..MAX_BLOCKS {
            rig.blocks(Input::Upper, 1);
            if rig.tunes.try_iter().any(|hz| hz > f64::from(CENTER)) {
                return;
            }
        }
        unreachable!("the scan did not go on");
    });
    let names = [
        "center_hz",
        "freq_hz",
        "state",
        "reason",
        "stops",
        "failed_checks",
    ];
    assert_eq!(
        told(&lines[1..], &names),
        [
            format!("state {UPPER} searching tone_not_confirmed"),
            format!("visit {FIRST_CENTER} tone_not_confirmed 0 1"),
        ]
    );
    assert!(number(&lines[1], "measured_db") > number(&lines[1], "threshold_db"));
}

/// A check has no level yet, so none of the channel before is told.
#[test]
fn a_priority_check_names_its_channel_without_a_level() {
    let mut rig = rig();
    let lines = logged(|| {
        start_with_priority(&mut rig, None);
        rig.until_owned(Input::Upper, true);
        rig.blocks(Input::Both, 3);
    });
    let states = only(lines, "state");
    assert_eq!(
        whole(&states)[1..],
        [format!(
            "state scan=cluster freq_hz={LOWER} state=checking reason=priority_check suppressed=0"
        )]
    );
}

/// The call ends while the channel with priority is checked, which has no
/// call. Its end is no failed check, and has no level of the other channel.
#[test]
fn a_call_that_ends_during_a_priority_check_is_told_and_is_no_failed_check() {
    let mut rig = rig();
    let lines = logged(|| {
        start_with_priority(&mut rig, Some(CtcssMode::Tone(123.0)));
        rig.until_owned(Input::Upper, true);
        rig.blocks(Input::Both, 3);
        rig.until_owned(Input::Lower, false);
        rig.blocks(Input::Lower, MAX_BLOCKS);
        rig.command(UiToDsp::SetScannerEnabled(false));
    });
    let end =
        format!("state scan=cluster freq_hz={UPPER} state=searching reason=hang_over suppressed=0");
    assert!(whole(&lines).contains(&end), "{lines:#?}");
    let counts = told(&only(lines, "visit"), &["stops", "failed_checks"]);
    assert_eq!(counts, ["visit 1 1"]);
}

/// Here the call ends just after the check, when the path is back on it.
#[test]
fn a_call_that_does_not_return_after_a_priority_check_is_no_failed_check() {
    let mut rig = rig();
    let lines = logged(|| {
        start_with_priority(&mut rig, Some(CtcssMode::Tone(123.0)));
        rig.until_owned(Input::Upper, true);
        rig.blocks(Input::Both, 3);
        // The check ends with its carrier, and then the call does.
        rig.blocks(Input::Upper, 2);
        rig.until_owned(Input::Quiet, false);
        rig.command(UiToDsp::SetScannerEnabled(false));
    });
    let states = told(&only(lines.clone(), "state"), &["freq_hz", "state"]);
    assert_eq!(
        states[1..],
        [
            format!("state {LOWER} checking"),
            format!("state {LOWER} searching"),
            format!("state {UPPER} searching"),
        ]
    );
    let counts = told(&only(lines, "visit"), &["stops", "failed_checks"]);
    assert_eq!(counts, ["visit 1 1"]);
}

/// Both calls end in the block that leaves the window. The one that was
/// heard is the reason of the visit, and the one that waited is told first.
#[test]
fn a_call_that_waits_when_the_window_is_left_has_its_end_before_the_visit() {
    let mut rig = rig();
    let mut channels = list(2);
    channels[0].priority = 1;
    channels[1].hang_ms = sdr_scanner::HANG_MAX_MS;
    rig.command(UiToDsp::UpdateScannerChannels(channels));
    let lines = logged(|| {
        rig.command(UiToDsp::StartBookmarkCluster {
            source_id: rig.state.source_id,
            priority_interruption: true,
        });
        rig.until_owned(Input::Upper, true);
        rig.blocks(Input::Both, SECOND);
        rig.until_owned(Input::Quiet, false);
        rig.blocks(Input::Quiet, 1);
    });
    let names = ["center_hz", "freq_hz", "state", "reason", "stops"];
    let told = told(&lines, &names);
    assert_eq!(
        told[told.len() - 3..],
        [
            format!("state {UPPER} searching carrier_ended"),
            format!("state {LOWER} searching hang_over"),
            format!("visit {FIRST_CENTER} hang_over 2"),
        ]
    );
}

#[test]
fn an_extra_visit_to_a_window_with_priority_is_marked_and_counted() {
    const WINDOWS: i32 = 8;
    let mut rig = rig();
    let mut channels = list(WINDOWS);
    channels[0].priority = 1;
    let lines = logged(|| {
        rig.bookmarks(channels);
        rig.blocks(Input::Quiet, 9 * QUIET_BLOCKS);
    });
    let visits = only(lines.clone(), "visit");
    let checked: Vec<_> = visits
        .iter()
        .filter(|line| line.field("priority_check") == Some("true"))
        .map(|line| line.field("center_hz"))
        .collect();
    assert_eq!(checked, [Some(FIRST_CENTER)]);
    let rotation = told(
        &only(lines, "rotation"),
        &["rotation_ms", "visits", "priority_checks"],
    );
    assert_eq!(rotation, ["rotation 1260 9 1"]);
}

/// A scan with one window never leaves it. Its visit ends with the scan.
#[test]
fn a_single_window_has_one_visit_and_no_rotation() {
    let mut rig = rig();
    let lines = logged(|| {
        rig.bookmarks(list(1));
        rig.blocks(Input::Quiet, 5 * QUIET_BLOCKS);
        rig.command(UiToDsp::SetScannerEnabled(false));
    });
    assert_eq!(lines[0].field("windows"), Some("1"));
    assert_eq!(
        whole(&lines)[1],
        format!(
            "visit scan=cluster center_hz={FIRST_CENTER} visit_ms=700 reason=switched_off \
             channels=2 stops=0 failed_checks=0"
        )
    );
    assert_eq!(lines.len(), 3);
}

#[test]
fn a_line_has_no_name_of_a_channel() {
    let mut rig = rig();
    let lines = logged(|| {
        rig.bookmarks(list(2));
        rig.until_owned(Input::Upper, true);
        rig.until_owned(Input::Quiet, false);
        rig.command(UiToDsp::SetScannerEnabled(false));
    });
    assert!(lines.len() > 5);
    let name = bookmark(OFFSET).key.name;
    let prefix = name.split(' ').next().unwrap();
    for line in whole(&lines) {
        assert!(!line.contains(prefix), "{line}");
    }
}
