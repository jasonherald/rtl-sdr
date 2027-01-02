//! What ends a Range Search.
use super::*;

/// The lines of the end of a search that is on a call in its first window.
fn ended_by(rig: Rig, end: impl FnOnce(&mut Rig, RangeEvents)) -> Vec<String> {
    let mut rig = on_block_clock(rig);
    let lines = logged(|| {
        let events = begin(&mut rig, 1, wide());
        rig.until_owned(Input::Lower, true);
        end(&mut rig, events);
    });
    assert!(rig.state.scan.cluster.is_none());
    let text = told(&lines, &["center_hz", "freq_hz", "reason"]);
    assert_eq!(text[1], format!("state {LOWER} opened"));
    text[2..].to_vec()
}

fn find_visit_and_stop(reason: &str) -> [String; 3] {
    [
        format!("find {LOWER} {reason}"),
        format!("visit {FIRST_CENTER} {reason}"),
        format!("scan stopped {reason}"),
    ]
}

/// The call that is in progress ends first, and then the visit.
#[test]
fn a_search_that_something_else_ends_says_what() {
    type End = fn(&mut Rig);
    let ends: [(End, _); 8] = [
        (
            |rig| rig.command(UiToDsp::SetScannerEnabled(false)),
            "switched_off",
        ),
        (
            |rig| rig.command(UiToDsp::TrySatelliteTune(137_900_000.0)),
            "live_tune",
        ),
        (|rig| rig.command(UiToDsp::Stop), "source_stopped"),
        (|rig| rig.read(Input::Disconnected), "source_stopped"),
        (|rig| rig.read(Input::End), "source_stopped"),
        (|rig| rig.read(Input::Gap), "iq_gap"),
        (
            |rig| rig.command(UiToDsp::SetSquelch(-50.0)),
            "other_command",
        ),
        (
            |rig| {
                rig.state.converter_offset_hz = 1_000.0;
                rig.read(Input::Lower);
            },
            "receiver_changed",
        ),
    ];
    for (end, reason) in ends {
        let told = ended_by(Rig::new(None), |rig, _events| end(rig));
        assert_eq!(told, find_visit_and_stop(reason));
    }
}

#[test]
fn a_manual_tune_or_a_recording_ends_the_search_with_that_reason() {
    let dir = tempfile::tempdir().unwrap();
    let recording = UiToDsp::StartAudioRecording(dir.path().join("call.wav"));
    for (command, reason) in [(recording, "recording"), (tune_request(145e6), "tuned")] {
        let (deferred, _tunes) = mpsc::channel();
        let rig = Rig::live(|mut receiver| {
            receiver.deferred = Some(deferred);
            Box::new(receiver)
        });
        let told = ended_by(rig, |rig, _events| rig.command(command));
        assert_eq!(told, find_visit_and_stop(reason));
    }
}

#[test]
fn a_panel_that_is_gone_ends_its_search_with_that_reason() {
    let told = ended_by(Rig::new(None), |rig, events| {
        drop(events);
        rig.read(Input::Lower);
    });
    assert_eq!(told, find_visit_and_stop("client_gone"));
}

#[test]
fn a_hop_of_a_search_that_fails_is_logged_at_once_and_ends_it() {
    let refused = SourceError::TuneFailed("PLL unlocked".into());
    let mut rig = rig();
    let lines = logged(|| {
        let _events = begin(&mut rig, 1, wide());
        rig.reject.send(refused).unwrap();
        rig.blocks(Input::Quiet, QUIET_BLOCKS);
    });
    assert_eq!(
        told(&lines, &["reason"]),
        [
            "scan started enabled",
            "visit dwell_over",
            "hop failed rejected",
            "scan stopped rejected",
        ]
    );
    assert!(number(&lines[2], "center_hz") > number(&lines[1], "center_hz"));
}

/// It goes after the check before a read, while the block is processed.
#[test]
fn a_panel_that_goes_during_a_block_is_told_as_gone() {
    let told = ended_by(Rig::new(None), |rig, events| {
        drop(events);
        crate::controller::cluster::process(&mut rig.state, &rig.tx, 0);
    });
    assert_eq!(told, find_visit_and_stop("client_gone"));
}

/// The queue of its events is full, and it is still there.
#[test]
fn a_panel_that_does_not_read_is_not_told_as_gone() {
    let mut rig = rig();
    let lines = logged(|| {
        let _events = begin(&mut rig, 1, wide());
        while rig.state.scan.cluster.is_some() {
            rig.blocks(Input::Quiet, 1);
        }
    });
    let end = told(&lines[lines.len() - 1..], &["reason"]);
    assert_eq!(end, ["scan stopped receive_failed"]);
}
