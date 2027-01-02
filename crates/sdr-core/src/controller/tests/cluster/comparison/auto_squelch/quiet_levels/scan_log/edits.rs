//! What the user changes while the scanner is on a channel.
use super::*;

#[test]
fn a_squelch_that_restarts_within_a_visit_is_not_from_memory() {
    let restarts: [&[fn() -> UiToDsp]; 2] = [
        &[
            || UiToDsp::SetAutoSquelch(false),
            || UiToDsp::SetAutoSquelch(true),
        ],
        &[|| UiToDsp::SetBandwidth(10_000.0)],
    ];
    for device in [SourceType::Airspy, SourceType::RtlSdr] {
        for commands in restarts {
            let scan = on_sample_clock(Scan::start(device, BLOCK));
            let mut scan = warm(scan);
            let lines = logged(|| {
                read_block(&mut scan.rig);
                for command in commands {
                    scan.rig.command(command());
                }
                scan.leave_channel(QUEUED + SETTLING_VISIT);
            });
            let text = told(&only(lines, "visit"), &["freq_hz", "squelch"]);
            assert_eq!(text, [format!("visit {FIRST} settled")], "{device:?}");
        }
    }
}

const COUNTS: [&str; 3] = ["reason", "channels", "locked_out"];

#[test]
fn a_scan_with_nothing_to_scan_says_so_and_neither_starts_nor_stops() {
    let mut scan = two_channels();
    let list = || UiToDsp::UpdateScannerChannels(vec![bookmark(OFFSET)]);
    let lines = logged(|| {
        scan.rig.command(UiToDsp::SetScannerEnabled(true));
        scan.rig.command(UiToDsp::SetScannerEnabled(false));
        scan.rig.command(list());
        scan.lock_out(OFFSET);
        scan.rig.command(UiToDsp::SetScannerEnabled(true));
        scan.rig
            .command(UiToDsp::UnlockScannerChannel(bookmark(OFFSET).key));
        scan.rig.command(UiToDsp::SetScannerEnabled(false));
    });
    assert_eq!(
        told(&lines, &COUNTS),
        [
            "nothing to scan enabled 0 0",
            "nothing to scan enabled 1 1",
            "scan started unlocked 1 0",
            "visit switched_off",
            "scan stopped switched_off 1 0",
        ]
    );
}

/// The first one keeps the channel in use, and the second one does not.
#[test]
fn a_new_list_during_a_scan_has_one_line_and_ends_the_count_of_the_rotation() {
    const CHANNELS: i32 = 9; // enough for a rotation to take a second
    let mut scan = warm(on_sample_clock(Scan::start_wide(CHANNELS)));
    let list: Vec<_> = scan.channels.iter().map(|&at| bookmark(at)).collect();
    let update = |channels: &[ScannerChannel]| UiToDsp::UpdateScannerChannels(channels.to_vec());
    let lines = logged(|| {
        scan.read_until(1_000, |scan| scan.center() == hz(4 * SPACING));
        scan.rig.command(update(&list[1..]));
        assert_eq!(scan.center(), hz(4 * SPACING));
        scan.read_until(1_000, |scan| scan.center() == hz(SPACING));
        // That was no full rotation, and this is one.
        for _ in 1..CHANNELS {
            scan.leave_channel(SETTLING_VISIT);
        }
        scan.rig.command(update(&list[5..]));
    });
    let others: Vec<_> = lines
        .into_iter()
        .filter(|line| line.message != "visit")
        .collect();
    let names = ["visits", "suppressed", "channels", "locked_out"];
    assert_eq!(
        told(&others, &names),
        [
            "scan list changed 8 0",
            "rotation 8 0",
            "scan list changed 4 0"
        ]
    );
}

/// The receiver can also be switched, or its stream can end.
#[test]
fn a_source_that_stops_during_a_scan_has_a_line_and_the_pause_does_not_count() {
    let scan = Scan::start_on(SourceType::Airspy, BLOCK, 0.0, &[OFFSET, -OFFSET, SPACING]);
    let mut scan = warm(on_sample_clock(scan));
    let wait = |scan: &Scan, seconds: usize| {
        let samples = samples(SCAN_RATE, seconds * 1_000);
        scan.cursor.fetch_add(samples, Ordering::Relaxed);
    };
    let source = scan.rig.state.source.take();
    let lines = logged(|| {
        wait(&scan, 1);
        scan.rig.command(UiToDsp::Stop);
        // As after a start that fails.
        crate::controller::stop_source(&mut scan.rig.state, &scan.rig.tx, Ended::StopCommand);
        wait(&scan, 100);
        // A hop in the pause ends one visit and starts the next.
        scan.lock_out(OFFSET);
        wait(&scan, 100);
        scan.rig.state.source = source;
        scan.rig.state.running = true;
        scan.leave_channel(SETTLING_VISIT);
        scan.leave_channel(SETTLING_VISIT);
    });
    let paused = "scan paused source_stopped";
    let names = ["reason", "visit_ms", "rotation_ms"];
    assert_eq!(told(&only(lines.clone(), "scan paused"), &names), [paused]);
    let visits: Vec<_> = only(lines.clone(), "visit")
        .iter()
        .map(|line| number(line, "visit_ms"))
        .collect();
    let rotations = only(lines, "rotation");
    assert_eq!(visits.len(), 3, "{visits:?}");
    assert!((1_000.0..1_020.0).contains(&visits[0]), "{visits:?}");
    assert!(visits[1..].iter().all(|ms| *ms <= 130.0), "{visits:?}");
    let sum: f64 = visits.iter().sum();
    assert_eq!(rotations.len(), 1);
    assert!((number(&rotations[0], "rotation_ms") - sum).abs() <= 3.0);
}

#[test]
fn the_time_before_a_source_starts_is_not_in_the_first_visit() {
    let mut scan = two_channels();
    scan.rig.state.running = false;
    let lines = logged(|| {
        scan.scan();
        let samples = samples(SCAN_RATE, 100_000);
        scan.cursor.fetch_add(samples, Ordering::Relaxed);
        scan.rig.state.running = true;
        scan.leave_channel(SETTLING_VISIT);
    });
    let visit_ms = number(&only(lines, "visit")[0], "visit_ms");
    assert!(visit_ms <= 630.0, "{visit_ms}");
}

/// The old client is stopped before the new one has connected.
#[test]
fn a_new_connection_to_a_server_is_a_pause() {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut scan = Scan::start(SourceType::RtlTcp, BLOCK).warm();
    scan.rig.state.network.host = "127.0.0.1".into();
    scan.rig.state.network.port = server.local_addr().unwrap().port();
    let lines = logged(|| scan.rig.command(UiToDsp::RetryRtlTcpNow));
    scan.rig.command(UiToDsp::Stop);
    let paused = told(&only(lines, "scan paused"), &["reason"]);
    assert_eq!(paused, ["scan paused source_stopped"]);
}
