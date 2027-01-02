//! What ends a cluster scan.
use super::*;

/// The lines after the start.
fn ended_by(rig: &mut Rig, end: impl FnOnce(&mut Rig)) -> Vec<String> {
    let lines = logged(|| {
        rig.bookmarks(list(2));
        end(rig);
    });
    assert_eq!(lines[0].message, "scan started");
    told(&lines[1..], &["center_hz", "reason"])
}

fn visit_and_stop(center_hz: &str, reason: &str) -> [String; 2] {
    [
        format!("visit {center_hz} {reason}"),
        format!("scan stopped {reason}"),
    ]
}

#[test]
fn a_scan_that_something_else_ends_says_what() {
    type End = fn(&mut Rig);
    let dir = tempfile::tempdir().unwrap();
    let recording = UiToDsp::StartAudioRecording(dir.path().join("call.wav"));
    let ends: [(End, _); 6] = [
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
        (|rig| rig.read(Input::Gap), "iq_gap"),
        (
            |rig| rig.command(UiToDsp::SetBandwidth(BANDWIDTH)),
            "other_command",
        ),
    ];
    for (end, reason) in ends {
        let mut rig = rig();
        let told = ended_by(&mut rig, end);
        assert_eq!(told, visit_and_stop(FIRST_CENTER, reason));
        assert!(rig.state.scan.cluster.is_none());
    }
    // The receiver of a manual tune takes it without an answer.
    let (deferred, _tunes) = mpsc::channel();
    let tunable = || {
        Rig::live(|mut receiver| {
            receiver.deferred = Some(deferred.clone());
            Box::new(receiver)
        })
    };
    for (command, reason) in [(recording, "recording"), (tune_request(145e6), "tuned")] {
        let mut rig = on_block_clock(tunable());
        let told = ended_by(&mut rig, |rig| rig.command(command));
        assert_eq!(told, visit_and_stop(FIRST_CENTER, reason));
    }
}

/// Also from a window away from the manual center, where the way back is a
/// tune of its own. Its time is in no visit.
#[test]
fn a_recording_ends_the_scan_in_a_window_away_from_home() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("call.wav");
    let mut rig = rig();
    let told = ended_by(&mut rig, |rig| {
        rig.blocks(Input::Quiet, QUIET_BLOCKS);
        rig.command(UiToDsp::StartAudioRecording(path));
    });
    assert_eq!(told[1..], visit_and_stop(SECOND_CENTER, "recording"));
}

#[test]
fn a_live_tune_that_fails_ends_the_scan_with_that_reason() {
    let mut rig = rig();
    let told = ended_by(&mut rig, |rig| {
        let error = SourceError::TuneFailed("PLL unlocked".into());
        rig.reject.send(error).unwrap();
        rig.command(UiToDsp::TrySatelliteTune(137_900_000.0));
    });
    assert_eq!(told, visit_and_stop(FIRST_CENTER, "live_tune_failed"));
}

#[test]
fn a_hop_that_fails_is_logged_at_once_and_ends_the_scan() {
    let rejected = || SourceError::TuneFailed("PLL unlocked".into());
    let lost = || SourceError::NotRunning;
    let unplugged = || SourceError::Disconnected {
        cause: "gone".into(),
    };
    let cases: [(fn() -> SourceError, _); 3] = [
        (rejected, "rejected"),
        (lost, "tune_lost"),
        (unplugged, "unplugged"),
    ];
    for (error, reason) in cases {
        let mut rig = rig();
        let told = ended_by(&mut rig, |rig| {
            rig.reject.send(error()).unwrap();
            rig.blocks(Input::Quiet, QUIET_BLOCKS);
        });
        // The window was never heard, so it has no visit.
        assert_eq!(
            told,
            [
                format!("visit {FIRST_CENTER} dwell_over"),
                format!("hop failed {SECOND_CENTER} {reason}"),
                format!("scan stopped {reason}"),
            ]
        );
    }
}

#[test]
fn a_scan_whose_first_window_fails_has_not_started_and_does_not_stop() {
    let refused = SourceError::TuneFailed("PLL unlocked".into());
    let mut rig = on_block_clock(Rig::new(Some(refused)));
    let lines = logged(|| rig.bookmarks(list(2)));
    assert_eq!(
        whole(&lines),
        [format!(
            "hop failed scan=cluster center_hz={FIRST_CENTER} reason=rejected"
        )]
    );
}

#[test]
fn a_client_that_is_gone_ends_its_scan_with_that_reason() {
    let mut rig = rig();
    let lines = logged(|| {
        drop(rig.start(false));
        rig.blocks(Input::Upper, MAX_PROBE_READS / 2);
        assert!(rig.state.scan.cluster.is_none());
    });
    let told = told(&lines, &["reason"]);
    assert_eq!(
        told[told.len() - 2..],
        ["visit client_gone", "scan stopped client_gone"]
    );
}

#[test]
fn a_scan_that_is_refused_to_a_client_says_why() {
    type Refuse = fn(&mut ClusterWindowRequest);
    let refusals: [(Refuse, _); 3] = [
        (|request| request.source_id.0 += 1, "source_changed"),
        (|request| request.center_hz += 1, "center_changed"),
        (|request| request.channels.clear(), "plan_rejected"),
    ];
    for (refuse, reason) in refusals {
        let mut rig = rig();
        let lines = logged(|| {
            let output = rig.request(refuse);
            assert!(matches!(
                output.events.try_recv().unwrap(),
                ClusterEvent::Rejected(_)
            ));
        });
        let expected = format!("scan not started scan=cluster reason={reason}");
        assert_eq!(whole(&lines), [expected]);
    }
}
