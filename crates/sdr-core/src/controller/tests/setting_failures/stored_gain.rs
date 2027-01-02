//! What is left of a gain in dB for the next open (#1248). The index has its
//! tests in `command_handlers/gain_index.rs`.
use super::*;

const DB: f64 = 30.0;
const TENTHS: i32 = 300;

/// The value itself is not possible.
#[test]
fn a_rejected_gain_leaves_the_stored_gain_as_it_was() {
    let mut session = Session::playing(SourceType::RtlSdr);
    session.state.rtl.tuner_gain_index = Some(2);
    let before = session.state.rtl.tuner_gain_tenths_db;
    assert_ne!(before, TENTHS);
    NEXT.set(Some((Call::Gain, || {
        SourceError::InvalidParameter("no such gain".into())
    })));
    session.command(UiToDsp::SetGain(DB));
    assert_eq!(session.state.rtl.tuner_gain_tenths_db, before);
    assert_eq!(session.state.rtl.tuner_gain_index, Some(2));
    session.command(UiToDsp::SetGain(DB));
    assert_eq!(session.state.rtl.tuner_gain_tenths_db, TENTHS);
    assert_eq!(session.state.rtl.tuner_gain_index, None);
}

#[test]
fn a_gain_sent_with_no_source_open_is_kept_for_the_next_open() {
    let mut session = Session::stopped(SourceType::RtlSdr);
    session.state.rtl.tuner_gain_index = Some(2);
    session.command(UiToDsp::SetGain(DB));
    assert_eq!(session.state.rtl.tuner_gain_tenths_db, TENTHS);
    assert_eq!(session.state.rtl.tuner_gain_index, None);
}

/// A transfer that failed has not judged the value. The user still wants it,
/// and the UI has saved it too.
#[test]
fn a_possible_gain_that_did_not_arrive_is_kept_for_the_next_open() {
    let unplugged: Make = || SourceError::Disconnected {
        cause: "gone".into(),
    };
    for (make, plays) in [(unknown_gain as Make, true), (unplugged, false)] {
        let mut session = Session::playing(SourceType::RtlSdr);
        NEXT.set(Some((Call::Gain, make)));
        session.command(UiToDsp::SetGain(DB));
        assert_eq!(session.state.running, plays);
        assert_eq!(session.state.rtl.tuner_gain_tenths_db, TENTHS);

        let mut session = Session::playing(SourceType::RtlSdr);
        NEXT.set(Some((Call::Gain, make)));
        session.command(UiToDsp::SetGainByIndex(1));
        assert_eq!(session.state.rtl.tuner_gain_index, Some(1));
    }
}
