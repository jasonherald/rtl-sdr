//! The health line while a scan has parked the main radio.
use super::*;
use sdr_types::diag;
use sdr_types::log_capture::{LogLine, capture};

const TOLERANCE_DB: f64 = 0.5;

/// The health line of the next block.
fn line(rig: &mut Rig) -> LogLine {
    let mut lines = capture("diag=debug", || rig.read(Input::Upper)).1;
    lines.retain(|line| line.target == diag::HEALTH);
    let [line] = <[LogLine; 1]>::try_from(lines).expect("one line");
    line
}

/// The stop gives the radio back to the manual channel, which is not in the
/// middle of the window. The last line is still about what was heard.
fn assert_stop_tells_the_window(mut rig: Rig, scan: &str) {
    line(&mut rig);
    let window = rig.state.center_freq;
    let mut lines = capture("diag=debug", || {
        rig.read(Input::Upper);
        assert!((rig.state.center_freq - window).abs() < 1.0, "moved on");
        stop_source(&mut rig.state, &rig.tx, Ended::StopCommand);
    })
    .1;
    lines.retain(|line| line.target == diag::HEALTH);
    let [stop] = <[LogLine; 1]>::try_from(lines).expect("one line");
    let window = format!("{window:.0}");
    let names = ["reason", "freq_hz"].map(|name| stop.field(name));
    assert_eq!(names, [Some("stop"), Some(&*window)]);
    assert_wideband_only(&stop, scan);
}

#[test]
fn the_line_of_a_stop_during_a_range_search_tells_the_window() {
    let mut rig = Rig::new(None);
    let _events = range::start(&mut rig, range::wide());
    assert_stop_tells_the_window(rig, "range_search");
}

#[test]
fn the_line_of_a_stop_during_a_cluster_scan_tells_the_window() {
    let mut rig = Rig::new(None);
    rig.bookmarks(vec![bookmark(-OFFSET), bookmark(OFFSET)]);
    assert_stop_tells_the_window(rig, "cluster");
}

/// The manual squelch of the rig is on, and measures nothing meanwhile.
fn assert_wideband_only(line: &LogLine, scan: &str) {
    assert_eq!(line.field("scan"), Some(scan));
    let channel = [
        "mode",
        "measured_db",
        "threshold_db",
        "noise_floor_db",
        "software_agc",
    ];
    assert_eq!(channel.map(|name| line.field(name)), [None; 5]);
    let level: f64 = line.field("wideband_db").unwrap().parse().unwrap();
    let expected = 20.0 * f64::from(AMPLITUDE).log10();
    assert!((level - expected).abs() < TOLERANCE_DB, "{level}");
}

#[test]
fn a_line_during_a_cluster_scan_has_no_values_of_the_parked_radio() {
    let mut rig = Rig::new(None);
    let _out = rig.start(false);
    assert_wideband_only(&line(&mut rig), "cluster");
}

#[test]
fn a_line_during_a_range_search_has_no_values_of_the_parked_radio() {
    let mut rig = Rig::new(None);
    let _events = range::start(&mut rig, range::wide());
    assert_wideband_only(&line(&mut rig), "range_search");
}
