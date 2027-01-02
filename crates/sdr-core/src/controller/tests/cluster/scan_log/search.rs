//! The log lines of a Range Search, on the same clock and receiver as those
//! of a cluster scan.
use super::super::range::{self, LOWER as LOW_HZ, UPPER as HIGH_HZ, begin, pair, stop, wide};
use super::*;
use crate::messages::{RangeEventKind as Event, RangeEvents};
use sdr_scanner::range::RangeSettings;
use sdr_scanner::range::sweep::{Command, Target};

mod ends;
mod limits;
mod refusals;

/// What a search of the two windows has in its first line and in its last.
const WIDE: &str = "lower_hz=145975000 upper_hz=146975000 spacing_hz=1000000 bandwidth_hz=12500 \
                    direction=up dwell_ms=100 hang_ms=500 channels=2 locked_out=0 windows=2 \
                    span_hz=160000";
/// The values that tell one line from another.
const NAMES: [&str; 7] = [
    "command",
    "center_hz",
    "freq_hz",
    "state",
    "reason",
    "stops",
    "known",
];

/// A search with its events. `target` is the last call that it had.
struct Running {
    rig: Rig,
    events: RangeEvents,
}

impl Running {
    fn new(settings: RangeSettings) -> Self {
        let mut rig = rig();
        let events = begin(&mut rig, 1, settings);
        Self { rig, events }
    }

    /// A search that is on a call, and has written its lines so far.
    fn on_call(settings: RangeSettings, input: Input) -> (Self, Target) {
        let mut started = None;
        logged(|| {
            let mut search = Self::new(settings);
            let target = search.call(input);
            started = Some((search, target));
        });
        started.unwrap()
    }

    /// Reads until there is a call, and returns what the panel knows it by.
    fn call(&mut self, input: Input) -> Target {
        self.rig.until_owned(input, true);
        let started = |event: crate::messages::RangeEvent| match event.kind {
            Event::HitStarted(hit) => Some(hit.target),
            _ => None,
        };
        let calls: Vec<_> = self.events.try_iter().filter_map(started).collect();
        *calls.last().expect("a call")
    }

    fn command(&mut self, command: Command) {
        self.rig.command(UiToDsp::RangeSearch(command));
    }

    /// Reads until the call is over, hang included.
    fn silence(&mut self) {
        self.rig.until_owned(Input::Quiet, false);
    }
}

/// A search with a call in the first of two windows.
#[test]
fn every_change_of_a_search_is_logged_with_its_reason() {
    let lines = logged(|| {
        let mut search = Running::new(wide());
        search.call(Input::Lower);
        search.silence();
        search.rig.blocks(Input::Quiet, QUIET_BLOCKS);
        stop(&mut search.rig, 1);
        stop(&mut search.rig, 1);
    });
    let second = lines[6].field("center_hz").unwrap().to_owned();
    assert!(second.parse::<u64>().unwrap() > LOW_HZ + 900_000);
    let told = told(&lines, &NAMES);
    assert_eq!(
        told,
        [
            "scan started enabled",
            &format!("state {LOWER} listening opened"),
            &format!("state {LOWER} hanging carrier_ended"),
            &format!("state {LOWER} searching hang_over"),
            &format!("find {LOWER} hang_over"),
            &format!("visit {FIRST_CENTER} hang_over 1"),
            &format!("visit {second} dwell_over 0"),
            "rotation 1",
            &format!("visit {FIRST_CENTER} switched_off 0"),
            "scan stopped switched_off",
        ]
    );
    assert!(
        lines
            .iter()
            .all(|line| line.field("scan") == Some("range_search"))
    );
}

#[test]
fn the_start_and_the_stop_of_a_search_say_what_it_covers_and_how() {
    for (auto, mode) in [(false, "manual"), (true, "auto")] {
        let mut rig = rig();
        rig.command(UiToDsp::SetAutoSquelch(auto));
        let lines = logged(|| {
            let _events = begin(&mut rig, 1, wide());
            stop(&mut rig, 1);
        });
        let text = whole(&lines);
        let scan =
            |what, reason| format!("{what} scan=range_search reason={reason} {WIDE} mode={mode}");
        assert_eq!(text[0], scan("scan started", "enabled"));
        assert_eq!(text[2], scan("scan stopped", "switched_off"));
        assert_eq!(text.len(), 3);
    }
}

#[test]
fn a_locked_out_frequency_is_counted_at_the_start() {
    let mut rig = rig();
    let (mut request, _events) = range::request(1, wide());
    request.locked.insert(LOW_HZ);
    let lines = logged(|| rig.command(UiToDsp::StartRangeSearch(Box::new(request))));
    let counts = told(&lines, &["channels", "locked_out", "windows"]);
    assert_eq!(counts, ["scan started 2 1 1"]);
}

#[test]
fn a_visit_and_a_pass_of_a_search_have_their_times() {
    let mut rig = rig();
    let lines = logged(|| {
        let _events = begin(&mut rig, 1, wide());
        rig.blocks(Input::Quiet, 2 * QUIET_BLOCKS);
    });
    let text = whole(&lines);
    assert_eq!(
        text[1],
        format!(
            "visit scan=range_search center_hz={FIRST_CENTER} visit_ms={QUIET_VISIT} \
             reason=dwell_over channels=1 stops=0 failed_checks=0"
        )
    );
    assert_eq!(
        text[3],
        "rotation scan=range_search rotation_ms=280 visits=2 priority_checks=0 stops=0 \
         suppressed=0"
    );
}

/// The level is that of the block that made the change, with the threshold
/// that it was compared with.
#[test]
fn a_call_of_a_search_says_what_it_measured() {
    let (mut search, _) = Running::on_call(pair(), Input::Upper);
    let lines = logged(|| search.silence());
    let state = |state, reason| {
        format!(
            "state scan=range_search freq_hz={UPPER} state={state} reason={reason} measured_db=# \
             threshold_db=# suppressed=0"
        )
    };
    let text = whole(&lines);
    assert_eq!(text[0], state("hanging", "carrier_ended"));
    assert_eq!(text[1], state("searching", "hang_over"));
    let gate = f64::from(GATE_DB);
    assert!((number(&lines[0], "threshold_db") - gate).abs() < 0.01);
    assert!(number(&lines[0], "measured_db") < gate);
}

/// How long it was heard, without the hang and the quiet parts.
#[test]
fn a_find_says_how_long_and_how_loud_and_whether_it_is_new() {
    const MORE_BLOCKS: u32 = 20;
    let (mut search, _) = Running::on_call(pair(), Input::Upper);
    let before = search.events.take_progress();
    let before = before.map_or(0, |progress| progress.active_samples);
    let lines = logged(|| {
        search.rig.blocks(Input::Upper, MORE_BLOCKS as usize);
        search.silence();
        search.call(Input::Upper);
        search.silence();
        search.call(Input::Lower);
        search.silence();
    });
    let finds = only(lines, "find");
    let text = whole(&finds);
    let before = f64::from(u32::try_from(before).unwrap()) / f64::from(RATE);
    let more = BLOCK.as_secs_f64() * f64::from(MORE_BLOCKS);
    let least = (before + more) * 1_000.0;
    let heard = number(&finds[0], "heard_ms");
    assert!((least..least + 30.0).contains(&heard), "{heard} of {least}");
    assert_eq!(
        text[0],
        format!(
            "find scan=range_search freq_hz={UPPER} reason=hang_over heard_ms={heard} peak_db=#"
        )
    );
    // 0.4 of full scale.
    assert!((number(&finds[0], "peak_db") + 8.0).abs() < 1.0);
    let known = told(&finds, &["freq_hz", "known"]);
    assert_eq!(
        known,
        [
            format!("find {UPPER}"),
            format!("find {UPPER} true"),
            format!("find {LOWER}"),
        ]
    );
}

/// The spectrum has a carrier that the squelch does not let through.
#[test]
fn a_carrier_that_is_rejected_says_why_and_is_no_find() {
    let mut rig = rig();
    rig.command(UiToDsp::SetSquelch(0.0));
    let lines = logged(|| {
        let _events = begin(&mut rig, 1, pair());
        rig.blocks(Input::Upper, MAX_BLOCKS);
        stop(&mut rig, 1);
    });
    let names = ["freq_hz", "state", "reason", "stops", "failed_checks"];
    assert_eq!(
        told(&lines[1..3], &names),
        [
            format!("state {UPPER} searching squelch_closed"),
            "visit switched_off 0 1".into(),
        ]
    );
    assert!(number(&lines[1], "measured_db") < number(&lines[1], "threshold_db"));
}

#[test]
fn a_hold_keeps_the_channel_after_the_hang_and_each_call_is_a_find() {
    let (mut search, target) = Running::on_call(wide(), Input::Lower);
    let lines = logged(|| {
        search.command(Command::Hold(target));
        search.silence();
        let next = search.call(Input::Lower);
        search.command(Command::Resume(next));
        search.silence();
        search.rig.blocks(Input::Quiet, 1);
    });
    let hz = target.frequency_hz;
    assert_eq!(
        told(&lines, &NAMES),
        [
            format!("command hold {hz}"),
            format!("state {hz} hanging carrier_ended"),
            format!("state {hz} held hang_over"),
            format!("find {hz} hang_over"),
            format!("state {hz} listening opened"),
            format!("command resume {hz}"),
            format!("state {hz} hanging carrier_ended"),
            format!("state {hz} searching hang_over"),
            format!("find {hz} hang_over true"),
            format!("visit {FIRST_CENTER} hang_over 2"),
        ]
    );
}

/// The command ends the call, so no `state` line does. The next call on the
/// channel is a new stop.
#[test]
fn a_call_that_the_user_ends_says_by_which_command() {
    type End = fn(Target) -> Command;
    let ends: [(End, _, _); 2] = [
        (Command::Skip, "skip", "skipped"),
        (Command::Resume, "resume", "resumed"),
    ];
    for (end, command, reason) in ends {
        let (mut search, target) = Running::on_call(pair(), Input::Upper);
        let lines = logged(|| {
            search.command(Command::Hold(target));
            // In the hang a resume ends the call as well.
            search.rig.blocks(Input::Quiet, 5);
            search.command(end(target));
            search.rig.blocks(Input::Quiet, SECOND);
            search.call(Input::Upper);
            stop(&mut search.rig, 1);
        });
        assert_eq!(
            told(&lines, &NAMES),
            [
                format!("command hold {UPPER}"),
                format!("state {UPPER} hanging carrier_ended"),
                format!("command {command} {UPPER}"),
                format!("find {UPPER} {reason}"),
                format!("state {UPPER} listening opened"),
                format!("find {UPPER} switched_off true"),
                format!("visit {FIRST_CENTER} switched_off 2"),
                "scan stopped switched_off".into(),
            ]
        );
    }
}

/// The hang is over, so there is no call to end.
#[test]
fn a_skip_of_a_held_channel_without_a_call_is_no_find() {
    let (mut search, target) = Running::on_call(pair(), Input::Upper);
    search.command(Command::Hold(target));
    search.silence();
    let lines = logged(|| search.command(Command::Skip(target)));
    assert_eq!(told(&lines, &NAMES), [format!("command skip {UPPER}")]);
}

#[test]
fn a_lockout_ends_the_visit_and_says_what_is_left() {
    let (mut search, target) = Running::on_call(pair(), Input::Upper);
    let lines = logged(|| {
        search.command(Command::Lockout(target));
        let target = search.call(Input::Lower);
        search.command(Command::Lockout(target));
    });
    let names = [
        "command",
        "center_hz",
        "freq_hz",
        "state",
        "reason",
        "channels",
        "locked_out",
    ];
    let text = told(&lines, &names);
    assert_eq!(
        text[..4],
        [
            format!("command lockout {UPPER}"),
            format!("find {UPPER} locked_out"),
            format!("visit {FIRST_CENTER} locked_out 2"),
            "scan list changed locked_out 2 1".into(),
        ]
    );
    let last = text.len();
    assert_eq!(
        text[last - 4..],
        [
            format!("command lockout {LOWER}"),
            format!("find {LOWER} locked_out"),
            format!(
                "visit {} locked_out 1",
                lines[last - 2].field("center_hz").unwrap()
            ),
            "scan stopped locked_out 2 2".into(),
        ]
    );
    assert_eq!(only(lines, "rotation"), []);
}

/// It does not restart the count of a pass: the rest has no line, and the
/// next one has both windows.
#[test]
fn a_pass_that_a_lockout_cuts_short_has_no_line() {
    let three = RangeSettings {
        upper_hz: LOW_HZ + 2_000_000,
        ..wide()
    };
    let lines = logged(|| {
        let mut search = Running::new(three);
        let target = search.call(Input::Lower);
        search.command(Command::Lockout(target));
        search.rig.blocks(Input::Quiet, 4 * QUIET_BLOCKS);
    });
    assert_eq!(only(lines.clone(), "visit").len(), 5);
    let passes = told(&only(lines, "rotation"), &["rotation_ms", "visits"]);
    assert_eq!(passes, ["rotation 280 2"]);
}

#[test]
fn a_command_for_a_call_that_is_over_is_logged_as_ignored() {
    let (mut search, target) = Running::on_call(pair(), Input::Upper);
    search.silence();
    let lines = logged(|| {
        search.command(Command::Skip(target));
        stop(&mut search.rig, 7);
    });
    assert_eq!(
        whole(&lines),
        [
            format!("command scan=range_search command=skip freq_hz={UPPER} ignored=true"),
            "command scan=range_search command=stop ignored=true".into(),
        ]
    );
}

/// The engine has a name for each call, for the transcript.
#[test]
fn a_line_of_a_search_has_no_name_of_a_call() {
    let (mut search, target) = Running::on_call(pair(), Input::Upper);
    let name = search.rig.state.transcription.owner.as_ref().unwrap();
    assert_eq!(name.name, format!("Range {HIGH_HZ} Hz"));
    let lines = logged(|| {
        search.command(Command::Hold(target));
        search.silence();
        stop(&mut search.rig, 1);
    });
    assert!(lines.len() > 4);
    for line in whole(&lines) {
        assert!(!line.contains("Range "), "{line}");
    }
}
