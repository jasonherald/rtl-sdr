//! What starts a cluster scan again, and what keeps it from that.
use super::*;
use sdr_types::log_capture::LogLine;

/// An edit ends the scan and starts a new one, both with the same reason.
#[test]
fn an_edit_starts_the_scan_again_and_says_why() {
    let locked = bookmark(OFFSET).key;
    let edits = [
        (
            UiToDsp::UpdateScannerChannels(list(1)),
            "channels_changed",
            "2 0 1",
        ),
        (
            UiToDsp::LockoutScannerChannel(locked.clone()),
            "locked_out",
            "2 1 1",
        ),
        (UiToDsp::UnlockScannerChannel(locked), "unlocked", "2 0 1"),
        (UiToDsp::SetSquelch(-50.0), "setting_changed", "2 0 1"),
    ];
    let mut rig = rig();
    logged(|| rig.bookmarks(list(2)));
    for (edit, reason, counts) in edits {
        let lines = logged(|| rig.command(edit));
        let names = ["reason", "channels", "locked_out", "windows"];
        let told = told(&lines, &names);
        assert!(told[0].starts_with(&format!("visit {reason} ")), "{told:?}");
        assert!(told[1].starts_with(&format!("scan stopped {reason} ")));
        assert_eq!(told[2..], [format!("scan started {reason} {counts}")]);
        // Past the limit of restarts in a second.
        rig.blocks(Input::Quiet, SECOND);
    }
}

#[test]
fn a_list_without_a_channel_has_nothing_to_scan() {
    let mut rig = rig();
    let lines = logged(|| {
        rig.bookmarks(vec![bookmark(OFFSET)]);
        let key = bookmark(OFFSET).key;
        rig.command(UiToDsp::LockoutScannerChannel(key));
    });
    assert_eq!(
        whole(&lines)[3..],
        ["nothing to scan scan=cluster reason=locked_out channels=1 locked_out=1"]
    );
}

#[test]
fn an_empty_list_has_nothing_to_scan() {
    let mut rig = rig();
    let lines = logged(|| {
        rig.bookmarks(list(1));
        rig.command(UiToDsp::UpdateScannerChannels(Vec::new()));
    });
    assert_eq!(
        whole(&lines)[3..],
        ["nothing to scan scan=cluster reason=channels_changed channels=0 locked_out=0"]
    );
}

/// The user drags the squelch for `steps` steps, 30 ms apart.
fn drag(rig: &mut Rig, steps: u8) {
    for step in 0..steps {
        rig.command(UiToDsp::SetSquelch(-60.0 + f32::from(step) / 10.0));
        rig.blocks(Input::Quiet, 3);
    }
}

/// No scan stops or starts twice in a row.
fn assert_paired(lines: &[LogLine]) {
    let mut runs = false;
    for line in lines {
        match &*line.message {
            "scan started" => assert!(!std::mem::replace(&mut runs, true), "{lines:#?}"),
            "scan stopped" => assert!(std::mem::take(&mut runs), "{lines:#?}"),
            _ => {}
        }
    }
}

#[test]
fn a_dragged_slider_restarts_the_scan_in_the_log_once_in_a_second() {
    let mut rig = rig();
    let lines = logged(|| {
        rig.bookmarks(list(2));
        drag(&mut rig, 50);
        // The last restart is told once the burst is over.
        rig.command(UiToDsp::SetAutoSquelch(true));
        rig.blocks(Input::Quiet, SECOND);
        rig.command(UiToDsp::SetScannerEnabled(false));
    });
    assert_paired(&lines);
    let mut ends = lines;
    ends.retain(|line| line.message.starts_with("scan "));
    assert_eq!(
        told(&ends, &["reason", "mode", "suppressed"]),
        [
            "scan started enabled manual",
            "scan stopped setting_changed manual",
            "scan started setting_changed manual 0",
            // The 34th edit, once the second is over.
            "scan stopped setting_changed manual",
            "scan started setting_changed manual 32",
            // The last of 51, each half with the values of its scan.
            "scan stopped setting_changed manual",
            "scan started setting_changed auto 16",
            "scan stopped switched_off auto",
        ]
    );
}

/// A restart that is not told leaves no visit either.
#[test]
fn a_visit_that_an_untold_restart_cuts_short_has_no_line() {
    let mut rig = rig();
    let lines = logged(|| {
        rig.bookmarks(list(1));
        drag(&mut rig, 20);
    });
    assert_eq!(
        told(&lines, &["reason"]),
        [
            "scan started enabled",
            "visit setting_changed",
            "scan stopped setting_changed",
            "scan started setting_changed",
        ]
    );
}

#[test]
fn a_scan_that_ends_during_the_burst_has_one_stop() {
    let mut rig = rig();
    let lines = logged(|| {
        rig.bookmarks(list(1));
        drag(&mut rig, 5);
        rig.command(UiToDsp::SetScannerEnabled(false));
        rig.blocks(Input::Quiet, SECOND);
    });
    assert_paired(&lines);
    assert_eq!(
        told(&lines[4..], &["reason"]),
        ["visit switched_off", "scan stopped switched_off"]
    );
}

/// The limits of the other lines go on through a restart.
#[test]
fn a_restart_does_not_lift_the_limit_of_the_states() {
    let mut rig = rig();
    let mut channels = list(1);
    channels[1].hang_ms = sdr_scanner::HANG_MAX_MS;
    let lines = logged(|| {
        rig.bookmarks(channels);
        for level in [-50.0, -51.0, -52.0, -53.0] {
            rig.until_owned(Input::Upper, true);
            rig.blocks(Input::Quiet, 2);
            rig.blocks(Input::Upper, 2);
            rig.command(UiToDsp::SetSquelch(level));
        }
    });
    let most = crate::controller::scanner::log::MAX_STATE_LINES as usize;
    assert_eq!(only(lines, "state").len(), most);
}

/// A failed restart is told at once, with the stop before it, also if the
/// limit is used up.
#[test]
fn a_restart_that_fails_says_why_and_is_never_held_back() {
    type Spoil = fn(&mut Rig);
    let causes: [(Spoil, _); 2] = [
        (|rig| rig.state.orbcomm.enabled = true, "receiver_busy"),
        (|rig| rig.state.sample_rate += 1.0, "rate_unverified"),
    ];
    for (spoil, reason) in causes {
        let mut rig = rig();
        let lines = logged(|| {
            rig.bookmarks(list(1));
            rig.command(UiToDsp::SetSquelch(-50.0));
            spoil(&mut rig);
            rig.command(UiToDsp::SetSquelch(-51.0));
        });
        assert_paired(&lines);
        assert!(rig.state.scan.cluster.is_none());
        assert_eq!(
            told(&lines[4..], &["scan", "reason"]),
            [
                "visit cluster setting_changed",
                "scan stopped cluster setting_changed",
                &format!("scan not started cluster {reason}"),
            ]
        );
    }
}

#[test]
fn a_converter_without_a_range_is_told() {
    let mut rig = rig();
    let lines = logged(|| {
        rig.bookmarks(list(1));
        rig.command(UiToDsp::SetConverterOffset(0.5));
    });
    assert_eq!(
        whole(&lines).last().map(String::as_str),
        Some("scan not started scan=cluster reason=converter")
    );
}

/// The sequential scanner goes on with the list, and has lines of its own.
#[test]
fn a_rejected_plan_is_told_before_the_sequential_scan_starts() {
    // The receiver takes the hop of that scan without an answer.
    let (deferred, _tunes) = mpsc::channel();
    let mut rig = on_block_clock(Rig::live(|mut receiver| {
        receiver.deferred = Some(deferred);
        Box::new(receiver)
    }));
    let mut channels = list(1);
    channels[0].demod_mode = sdr_types::DemodMode::Wfm;
    let lines = logged(|| {
        rig.bookmarks(list(1));
        rig.command(UiToDsp::UpdateScannerChannels(channels));
    });
    assert!(rig.state.scan.scanner.is_enabled());
    assert_eq!(
        told(&lines[2..], &["scan", "reason"])[..3],
        [
            "scan stopped cluster channels_changed",
            "scan not started cluster plan_rejected",
            "scan started sequential enabled",
        ]
    );
}

#[test]
fn a_manual_tune_that_cannot_be_restored_keeps_the_scan_off() {
    let mut rig = rig();
    let lines = logged(|| {
        rig.bookmarks(list(2));
        rig.blocks(Input::Quiet, QUIET_BLOCKS);
        rig.reject.send(SourceError::NotRunning).unwrap();
        rig.command(UiToDsp::SetSquelch(-50.0));
    });
    assert_eq!(
        told(&lines[2..], &["center_hz", "reason"]),
        [
            &format!("visit {SECOND_CENTER} setting_changed"),
            "scan stopped setting_changed",
            "scan not started restore_failed",
        ]
    );
}

#[test]
fn a_first_window_that_fails_after_an_edit_is_told_after_the_stop() {
    let mut rig = rig();
    let lines = logged(|| {
        rig.bookmarks(list(1));
        rig.reject
            .send(SourceError::TuneFailed("PLL unlocked".into()))
            .unwrap();
        rig.command(UiToDsp::SetSquelch(-50.0));
    });
    assert_eq!(
        told(&lines[2..], &["reason"]),
        ["scan stopped setting_changed", "hop failed rejected"]
    );
}

#[test]
fn a_scan_that_nobody_listens_to_any_more_does_not_start() {
    let mut rig = rig();
    let lines = logged(|| {
        rig.request(|request| request.events = mpsc::channel().0);
        rig.bookmarks(list(1));
        rig.ui = mpsc::channel().1;
        rig.command(UiToDsp::SetSquelch(-50.0));
    });
    assert!(rig.state.scan.cluster.is_none());
    assert_eq!(
        told(&lines, &["reason"]),
        [
            "scan not started client_gone",
            "scan started enabled",
            "visit setting_changed",
            "scan stopped setting_changed",
            "scan not started client_gone",
        ]
    );
}

/// The lines of a cluster scan do not cover it.
#[test]
fn range_search_has_no_scan_lines_yet() {
    let mut rig = rig();
    let lines = logged(|| {
        let events = range::start(&mut rig, range::wide());
        rig.blocks(Input::Quiet, SECOND);
        rig.blocks(Input::Lower, SECOND);
        rig.command(UiToDsp::SetScannerEnabled(false));
        assert!(rig.state.scan.cluster.is_none());
        assert!(events.try_iter().count() > 1, "it ran");
    });
    assert_eq!(whole(&lines), [""; 0]);
}
