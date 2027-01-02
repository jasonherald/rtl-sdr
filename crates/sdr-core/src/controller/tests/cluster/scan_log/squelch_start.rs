//! Whether auto-squelch knew its channel before the call, by the line for the
//! opening.
use super::*;
use crate::messages::AgcType;

/// Longer than the detector needs for a level.
const KNOWN: usize = 30;

fn auto_rig() -> Rig {
    let mut rig = rig();
    rig.state.gain.airspy.agc = AgcType::Off;
    rig.command(UiToDsp::SetAutoSquelch(true));
    rig
}

fn opening(rig: &mut Rig) -> Option<String> {
    let lines = logged(|| {
        rig.until_owned(Input::Upper, true);
        rig.until_owned(Input::Noise, false);
    });
    let states = only(lines, "state");
    let mut openings = states
        .iter()
        .filter(|line| line.field("state") == Some("listening"));
    let opening = openings.next().expect("a call");
    assert!(states.iter().all(|line| {
        line.field("state") == Some("listening") || line.field("squelch").is_none()
    }));
    opening.field("squelch").map(Into::into)
}

#[test]
fn an_opening_says_if_the_squelch_knew_the_channel() {
    let mut rig = auto_rig();
    rig.bookmarks(list(1));
    assert_eq!(opening(&mut rig).as_deref(), Some("settled"));
    rig.blocks(Input::Noise, KNOWN);
    assert_eq!(opening(&mut rig).as_deref(), Some("remembered"));
}

#[test]
fn an_opening_with_a_manual_squelch_does_not_say_how_it_started() {
    let mut rig = rig();
    rig.bookmarks(list(1));
    rig.blocks(Input::Noise, KNOWN);
    assert_eq!(opening(&mut rig), None);
}

/// Each of them starts the scan again, or ends it until the user does.
#[test]
fn no_level_outlives_a_change_of_the_receiver() {
    let changes: [fn() -> UiToDsp; 6] = [
        || UiToDsp::SetGain(10.0),
        || UiToDsp::SetDecimation(2),
        || UiToDsp::SetIqCorrection(true),
        || UiToDsp::SetNbEnabled(true),
        || UiToDsp::SetDcBlocking(false),
        || UiToDsp::SetAutoSquelch(true),
    ];
    for change in changes {
        let mut rig = auto_rig();
        rig.bookmarks(list(1));
        rig.blocks(Input::Noise, KNOWN);
        let name = format!("{:?}", change());
        rig.command(change());
        if rig.state.scan.cluster.is_none() {
            rig.bookmarks(list(1));
        }
        assert_eq!(opening(&mut rig).as_deref(), Some("settled"), "{name}");
    }
}

#[test]
fn a_receiver_that_controls_its_gain_has_no_levels() {
    let mut rig = auto_rig();
    rig.state.gain.airspy.agc = AgcType::Hardware;
    rig.bookmarks(list(1));
    rig.blocks(Input::Noise, KNOWN);
    assert_eq!(opening(&mut rig).as_deref(), Some("settled"));
}
