//! What a line tells of the blocks since the one before, and what a stall
//! and a stop do with them.
use super::*;

/// An amplitude of 0 dBFS.
pub(super) const LOUDEST: f32 = 1.0;
pub(super) const LOUDEST_DB: f64 = 0.0;
/// Longer than the window of the limit on jump lines.
const LIMIT_WINDOW: Duration = Duration::from_millis(1100);
/// Longer than the slowest RTL-SDR takes from one transfer to the next.
const BETWEEN_TRANSFERS: Duration = Duration::from_millis(530);

/// A session whose wideband jumps have used up their limit. The level is
/// where it was before.
pub(super) fn limited() -> Session {
    let mut session = Session::quiet();
    let lines = health_lines(|| {
        session.block();
        session.next(LOUD);
        session.next(QUIET);
    });
    assert_eq!(reasons(&lines), ["summary", "jump", "jump"]);
    session
}

#[test]
fn the_peak_of_a_burst_without_a_line_is_on_the_next_line_and_only_there() {
    let mut session = limited();
    let lines = health_lines(|| {
        session.next(LOUDEST);
        session.next(QUIET);
    });
    assert!(lines.is_empty(), "{lines:?}");
    // The summary is due 5 s after the first, and four looks have passed.
    let rest = HEALTH_SUMMARY_INTERVAL.saturating_sub(HEALTH_MEASURE_INTERVAL * 4);
    let summary = only(health_lines(|| session.play(rest)));
    assert_eq!(
        values(&summary, ["reason", "suppressed"]),
        ["summary", "2"].map(Some)
    );
    assert_level(&summary, "wideband_db", QUIET_DB);
    assert_level(&summary, "wideband_peak_db", LOUDEST_DB);
    assert_eq!(summary.field("peak_center_hz"), None, "the same center");
    assert_level(&session.next_summary(), "wideband_peak_db", QUIET_DB);
}

/// A summary and a stop have the peak of the same time as their range. The
/// jump lines in between have told a part of it.
#[test]
fn the_peak_of_a_jump_is_since_the_last_line_and_the_others_since_the_last_summary() {
    let end_by_summary = |session: &mut Session| session.play(HEALTH_SUMMARY_INTERVAL);
    let end_by_stop = |session: &mut Session| {
        session.next(QUIET);
        stop_source(&mut session.state, &session.tx, Ended::StopCommand);
    };
    let ends: [fn(&mut Session); 2] = [end_by_summary, end_by_stop];
    for (end, reason) in ends.into_iter().zip(["summary", "stop"]) {
        let mut session = Session::quiet();
        let lines = health_lines(|| {
            session.block();
            session.next(LOUDEST);
            session.next(QUIET);
            session.play(LIMIT_WINDOW);
            session.next(LOUD);
            session.next(QUIET);
            end(&mut session);
        });
        let (last, jumps) = lines[1..].split_last().unwrap();
        assert_eq!(reasons(jumps), ["jump"; 4]);
        for (jump, peak) in jumps.iter().zip([LOUDEST_DB, QUIET_DB, LOUD_DB, QUIET_DB]) {
            assert_level(jump, "wideband_peak_db", peak);
        }
        assert_eq!(last.field("reason"), Some(reason));
        assert_level(last, "wideband_max_db", LOUDEST_DB);
        assert_level(last, "wideband_peak_db", LOUDEST_DB);
        assert_level(last, "wideband_min_db", QUIET_DB);
    }
}

/// The mean goes across a gap that is no stall. The counters, or the marker
/// of the stream, are what tells of it.
#[test]
fn a_gap_inside_a_period_does_not_end_it_and_shows_in_the_stream_fields() {
    /// Half the power of the loud block, and next to nothing of the quiet.
    const HALF_DB: f64 = LOUD_DB - 2.97;
    let lost = |pairs| Receiver {
        loss: Some(IqLossSnapshot {
            live: IqLoss {
                driver: pairs,
                bridge: pairs,
            },
            ..Default::default()
        }),
        segment: None,
    };
    let marked = |segment| Receiver {
        loss: None,
        segment: Some(segment),
    };
    let gaps = [
        (
            SourceType::Airspy,
            lost(0),
            lost(5),
            [Some("5"), Some("5"), None],
        ),
        (
            SourceType::RtlSdr,
            marked(1),
            marked(2),
            [None, None, Some("2")],
        ),
    ];
    for (source_type, before, after, stream) in gaps {
        let mut session = Session::playing(source_type, before);
        let lines = health_lines(|| {
            session.block();
            wait(MOMENT);
            AMPLITUDE.set(LOUD);
            session.block();
            session.state.source = Some(Box::new(after));
            session.next(QUIET);
        });
        assert_eq!(reasons(&lines), ["summary", "jump"]);
        assert_level(&lines[1], "wideband_db", HALF_DB);
        assert_eq!(values(&lines[1], STREAM), stream);
    }
}

/// The blocks since the last line, and the jumps over the limit.
#[test]
fn a_stop_writes_what_no_line_has_told() {
    let mut session = limited();
    let line = only(health_lines(|| {
        session.next(LOUDEST);
        wait(MOMENT);
        AMPLITUDE.set(LOUD);
        session.block();
        stop_source(&mut session.state, &session.tx, Ended::StopCommand);
    }));
    let names = ["reason", "suppressed", "freq_hz"];
    assert_eq!(values(&line, names), ["stop", "1", HOME].map(Some));
    assert_level(&line, "wideband_db", LOUD_DB);
    assert_level(&line, "wideband_peak_db", LOUDEST_DB);
}

#[test]
fn the_end_of_a_file_writes_what_no_line_has_told() {
    let mut session = Session::playing(SourceType::File, Receiver::default());
    let lines = health_lines(|| {
        session.block();
        session.next(QUIET);
        ENDED.set(true);
        session.block();
    });
    assert_eq!(reasons(&lines), ["summary", "stop"]);
    // The last look was complete, so the line has its mean.
    assert_level(&lines[1], "wideband_db", QUIET_DB);
}

#[test]
fn a_stop_right_after_a_line_writes_nothing() {
    let mut session = Session::quiet();
    let lines = health_lines(|| {
        session.block();
        stop_source(&mut session.state, &session.tx, Ended::StopCommand);
        stop_source(&mut session.state, &session.tx, Ended::StopCommand);
    });
    assert_eq!(reasons(&lines), ["summary"]);
}

/// The blocks before and after a stall are not one measurement. The peak
/// of those before it is still told.
#[test]
fn a_look_has_no_blocks_from_before_a_stall() {
    let mut session = Session::quiet();
    let lines = health_lines(|| {
        session.block();
        wait(MOMENT);
        AMPLITUDE.set(LOUD);
        session.block();
        wait(diag::HEALTH_STALL + MOMENT);
        AMPLITUDE.set(QUIET);
        session.block();
        session.play(HEALTH_MEASURE_INTERVAL * 2);
    });
    assert_eq!(reasons(&lines), ["summary"]);
    let summary = session.next_summary();
    assert_level(&summary, "wideband_db", QUIET_DB);
    assert_level(&summary, "wideband_peak_db", LOUD_DB);
}

/// A slow RTL-SDR delivers eight reads at once, twice a second. The period
/// ends with the first of them, and the others belong to the next.
#[test]
fn the_pause_between_two_transfers_is_no_stall() {
    const READS: usize = 8;
    /// Seven quiet reads and a loud one.
    const MIXED_DB: f64 = QUIET_DB + 11.27;
    let mut session = Session::quiet();
    let lines = health_lines(|| {
        session.block();
        for amplitude in [QUIET, LOUD, LOUD] {
            wait(BETWEEN_TRANSFERS);
            AMPLITUDE.set(amplitude);
            for _ in 0..READS {
                session.block();
            }
        }
    });
    let moved: Vec<_> = lines.iter().map(|line| line.field("moved")).collect();
    assert_eq!(moved, [None, Some("wideband"), Some("wideband")]);
    assert_level(&lines[1], "wideband_db", MIXED_DB);
    assert_level(&lines[2], "wideband_db", LOUD_DB);
}

/// Samples can be finite and their sum not. The peak is that of one block.
#[test]
fn a_mean_that_is_not_finite_is_left_out() {
    const HUGE: f32 = 3e17;
    let mut session = Session::quiet();
    AMPLITUDE.set(HUGE);
    let line = session.first_line();
    let names = ["wideband_db", "wideband_min_db", "wideband_max_db"];
    assert_eq!(values(&line, names), [None; 3]);
    assert!(number(&line, "wideband_peak_db") > LOUDEST_DB);
}
