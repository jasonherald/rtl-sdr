//! The log line of a scan that a Range Search keeps from starting. A search
//! that does not start has `scan not started` (`scan_log/search/refusals.rs`).
use super::*;
use crate::controller::tests::source_lines::{lines, only};
use sdr_types::log_capture::LogLine;

fn refused(rig: &mut Rig, command: UiToDsp, reason: &str) -> LogLine {
    let line = only(lines("command refused", || rig.command(command)));
    assert_eq!(line.field("reason"), Some(reason), "{line:?}");
    assert_eq!(line.level, tracing::Level::DEBUG);
    line
}

#[test]
fn a_running_search_keeps_the_scanner_from_starting() {
    let mut rig = Rig::new(None);
    let _events = start(&mut rig, pair());
    let line = refused(&mut rig, UiToDsp::SetScannerEnabled(true), "range_search");
    assert_eq!(line.field("command"), Some("SetScannerEnabled"));
}
