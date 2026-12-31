//! The lines at the end of a session and at the start of the next one.
use super::*;

fn switch(session: &mut Session, source_type: SourceType) {
    let id = crate::messages::SourceSelectionId(1);
    session.command(UiToDsp::SetSourceType { id, source_type });
}

/// The last session's level is no reference for the next one.
#[test]
fn each_play_starts_with_a_summary() {
    let mut session = Session::quiet();
    let lines = health_lines(|| {
        session.block();
        session.command(UiToDsp::Stop);
        session.command(UiToDsp::Start);
        session.next(LOUD);
    });
    assert_eq!(reasons(&lines), ["summary", "summary"]);
}

#[test]
fn a_switch_of_the_source_ends_one_session_and_starts_another() {
    let mut session = Session::quiet();
    let lines = health_lines(|| {
        session.block();
        session.next(QUIET);
        switch(&mut session, SourceType::Airspy);
        assert!(session.state.running);
        session.next(LOUD);
    });
    assert_eq!(reasons(&lines), ["summary", "stop", "summary"]);
    // The old one tells its own gain, and the new one its own level.
    assert!(lines[1].field("gain_db").is_some());
    assert!(lines[2].field("gain_step").is_some());
    assert_level(&lines[2], "wideband_peak_db", LOUD_DB);
    assert_level(&lines[2], "wideband_min_db", LOUD_DB);
}

#[test]
fn a_source_that_does_not_open_leaves_nothing_for_the_next_play() {
    let mut session = Session::quiet();
    let lines = health_lines(|| {
        session.block();
        session.next(QUIET);
        REFUSES.set(true);
        switch(&mut session, SourceType::Airspy);
        assert!(!session.state.running);
        session.command(UiToDsp::Start);
        assert!(!session.state.running);
        REFUSES.set(false);
        session.command(UiToDsp::Start);
        assert!(session.state.running);
        session.next(LOUD);
    });
    assert_eq!(reasons(&lines), ["summary", "stop", "summary"]);
    assert_level(&lines[2], "wideband_min_db", LOUD_DB);
}
