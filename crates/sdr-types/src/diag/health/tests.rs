//! When a health line is due, and what it says beside the values.
use super::*;

const FLOOR_DB: f32 = -50.0;
const AWAY_DB: f32 = FLOOR_DB + HEALTH_JUMP_DB;
const TICK: Duration = Duration::from_nanos(1);

fn just_less(time: Duration) -> Duration {
    time.saturating_sub(TICK)
}

/// Both wideband levels are `wideband`, both of the channel `channel`.
fn levels(wideband: f32, channel: f32) -> HealthLevels {
    HealthLevels {
        wideband_db: Some(wideband),
        wideband_peak_db: Some(wideband),
        measured_db: Some(channel),
        threshold_db: Some(channel),
    }
}

const fn no_jump(reason: &'static str, suppressed: u64) -> HealthLine {
    HealthLine {
        reason,
        moved: None,
        from_db: None,
        to_db: None,
        wideband_min_db: None,
        wideband_max_db: None,
        suppressed,
    }
}

const fn summary(suppressed: u64) -> HealthLine {
    no_jump("summary", suppressed)
}

/// A jump that is the first since the last line of its kind.
const fn jump(moved: &'static str, from_db: f32, to_db: f32) -> HealthLine {
    HealthLine {
        reason: "jump",
        moved: Some(moved),
        from_db: Some(from_db),
        to_db: Some(to_db),
        wideband_min_db: None,
        wideband_max_db: None,
        suppressed: 0,
    }
}

/// The line without its range, which most tests are not about.
fn no_range(line: HealthLine) -> HealthLine {
    HealthLine {
        wideband_min_db: None,
        wideband_max_db: None,
        ..line
    }
}

/// A log that has written its first summary, and tells its lines.
struct Rig(HealthLog, Instant);

impl Rig {
    fn started() -> Self {
        let mut rig = Self(HealthLog::default(), Instant::now());
        assert_eq!(rig.at(Duration::ZERO, FLOOR_DB, FLOOR_DB), [summary(0)]);
        rig
    }

    fn see(&mut self, after: Duration, levels: HealthLevels) -> Vec<HealthLine> {
        let lines = self.0.observe(levels, self.1 + after);
        lines.into_iter().flatten().map(no_range).collect()
    }

    /// Looks at these levels, and returns the range of the last line.
    fn range(&mut self, after: Duration, wideband: f32) -> Option<[Option<f32>; 2]> {
        let lines = self.0.observe(levels(wideband, FLOOR_DB), self.1 + after);
        let last = lines.into_iter().flatten().last();
        last.map(|line| [line.wideband_min_db, line.wideband_max_db])
    }

    fn at(&mut self, after: Duration, wideband: f32, channel: f32) -> Vec<HealthLine> {
        self.see(after, levels(wideband, channel))
    }
}

#[test]
fn the_levels_are_due_at_the_first_block_and_then_once_in_each_interval() {
    let start = Instant::now();
    let mut log = HealthLog::default();
    assert!(log.is_due(start));
    log.observe(HealthLevels::default(), start);
    let times = [just_less(HEALTH_MEASURE_INTERVAL), HEALTH_MEASURE_INTERVAL];
    assert_eq!(times.map(|after| log.is_due(start + after)), [false, true]);
    // A period that is given up starts again.
    let again = start + HEALTH_MEASURE_INTERVAL;
    log.restart(again);
    assert_eq!(times.map(|after| log.is_due(again + after)), [false, true]);
}

/// Neither a jump at the time of a summary nor a late block moves it.
#[test]
fn summaries_stay_on_their_schedule_across_a_jump() {
    const LATE: Duration = Duration::from_millis(130);
    let mut rig = Rig::started();
    let second = HEALTH_SUMMARY_INTERVAL + LATE;
    assert_eq!(
        rig.at(just_less(HEALTH_SUMMARY_INTERVAL), FLOOR_DB, FLOOR_DB),
        []
    );
    assert_eq!(
        rig.at(second, AWAY_DB, FLOOR_DB),
        [jump("wideband", FLOOR_DB, AWAY_DB), summary(0)]
    );
    let third = HEALTH_SUMMARY_INTERVAL * 2;
    assert_eq!(rig.at(just_less(third), AWAY_DB, FLOOR_DB), []);
    assert_eq!(rig.at(third, AWAY_DB, FLOOR_DB), [summary(0)]);
}

/// A stalled source owes one summary when it comes back, not all.
#[test]
fn a_long_silence_is_followed_by_one_summary_and_a_new_schedule() {
    let mut rig = Rig::started();
    let back = HEALTH_SUMMARY_INTERVAL * 3 + TICK;
    assert_eq!(rig.at(back, FLOOR_DB, FLOOR_DB), [summary(0)]);
    let next = back + HEALTH_SUMMARY_INTERVAL;
    assert_eq!(rig.at(just_less(next), FLOOR_DB, FLOOR_DB), []);
    assert_eq!(rig.at(next, FLOOR_DB, FLOOR_DB), [summary(0)]);
}

#[test]
fn a_move_by_the_step_in_either_direction_is_a_jump_and_a_smaller_one_is_not() {
    const LESS_DB: f32 = HEALTH_JUMP_DB - 0.5;
    for sign in [1.0, -1.0] {
        let mut rig = Rig::started();
        let away = FLOOR_DB + sign * HEALTH_JUMP_DB;
        assert_eq!(rig.at(TICK, FLOOR_DB + sign * LESS_DB, FLOOR_DB), []);
        assert_eq!(
            rig.at(TICK, away, FLOOR_DB),
            [jump("wideband", FLOOR_DB, away)]
        );
        // The next one is measured from here.
        assert_eq!(rig.at(TICK, away, FLOOR_DB), []);
        assert_eq!(
            rig.at(TICK, FLOOR_DB, FLOOR_DB),
            [jump("wideband", away, FLOOR_DB)]
        );
    }
}

/// Small moves add up: each is compared with the last line that counts,
/// not with the measurement before it.
#[test]
fn a_level_that_creeps_away_is_a_jump_once_it_has_moved_by_the_step() {
    const CREEP_DB: f32 = HEALTH_JUMP_DB / 4.0;
    let mut rig = Rig::started();
    let seen = [1.0, 2.0, 3.0, 4.0, 5.0]
        .map(|steps| rig.at(TICK, FLOOR_DB + steps * CREEP_DB, FLOOR_DB).len());
    assert_eq!(seen, [0, 0, 0, 1, 0]);
}

#[test]
fn a_jump_names_the_level_that_moved_and_where_it_was() {
    let still = levels(FLOOR_DB, FLOOR_DB);
    let away = Some(AWAY_DB);
    let moves = [
        (
            "wideband",
            HealthLevels {
                wideband_db: away,
                ..still
            },
        ),
        (
            "wideband_peak",
            HealthLevels {
                wideband_peak_db: away,
                ..still
            },
        ),
        (
            "measured",
            HealthLevels {
                measured_db: away,
                ..still
            },
        ),
        (
            "threshold",
            HealthLevels {
                threshold_db: away,
                ..still
            },
        ),
    ];
    for (name, levels) in moves {
        let mut rig = Rig::started();
        assert_eq!(rig.see(TICK, levels), [jump(name, FLOOR_DB, AWAY_DB)]);
    }
}

#[test]
fn a_wideband_burst_is_logged_in_a_second_in_which_the_channel_used_up_its_limit() {
    let mut rig = Rig::started();
    for channel in [AWAY_DB, FLOOR_DB] {
        assert_eq!(rig.at(TICK, FLOOR_DB, channel).len(), 1);
    }
    assert_eq!(rig.at(TICK, FLOOR_DB, AWAY_DB), []);
    assert_eq!(
        rig.at(TICK, AWAY_DB, AWAY_DB),
        [jump("wideband", FLOOR_DB, AWAY_DB)]
    );
    assert_eq!(
        rig.at(TICK, FLOOR_DB, AWAY_DB),
        [jump("wideband", AWAY_DB, FLOOR_DB)]
    );
}

/// The channel's lines do not carry a slow wideband move along.
#[test]
fn a_line_for_the_channel_leaves_the_wideband_reference_alone() {
    const HALF_DB: f32 = HEALTH_JUMP_DB / 2.0;
    let mut rig = Rig::started();
    assert_eq!(rig.at(TICK, FLOOR_DB + HALF_DB, AWAY_DB).len(), 1);
    assert_eq!(
        rig.at(TICK, AWAY_DB, AWAY_DB),
        [jump("wideband", FLOOR_DB, AWAY_DB)]
    );
}

/// Each jump moves its own reference only.
#[test]
fn a_jump_leaves_the_reference_of_the_other_level_of_its_kind_alone() {
    const HALF_DB: f32 = FLOOR_DB + HEALTH_JUMP_DB / 2.0;
    let mut rig = Rig::started();
    let mut wideband = |mean, peak| {
        let mut levels = levels(mean, FLOOR_DB);
        levels.wideband_peak_db = Some(peak);
        rig.see(TICK, levels)
    };
    assert_eq!(
        wideband(AWAY_DB, HALF_DB),
        [jump("wideband", FLOOR_DB, AWAY_DB)]
    );
    assert_eq!(
        wideband(AWAY_DB, AWAY_DB),
        [jump("wideband_peak", FLOOR_DB, AWAY_DB)]
    );
}

/// However often a level is looked at, one move is one jump.
#[test]
fn a_jump_over_the_limit_is_counted_once_and_gets_no_line_later() {
    const LOOKS: usize = 4;
    let mut rig = Rig::started();
    for level in [AWAY_DB, FLOOR_DB] {
        assert_eq!(rig.at(TICK, level, FLOOR_DB).len(), 1);
    }
    for _ in 0..LOOKS {
        assert_eq!(rig.at(TICK, AWAY_DB, FLOOR_DB), []);
    }
    let after = TICK + super::super::LIMIT_WINDOW;
    assert_eq!(rig.at(after, AWAY_DB, FLOOR_DB), []);
    // The next jump tells of it, and starts where the level was.
    let next = HealthLine {
        suppressed: 1,
        ..jump("wideband", AWAY_DB, FLOOR_DB)
    };
    assert_eq!(rig.at(after, FLOOR_DB, FLOOR_DB), [next]);
    assert_eq!(
        rig.at(HEALTH_SUMMARY_INTERVAL, FLOOR_DB, FLOOR_DB),
        [summary(0)]
    );
}

/// Two bursts of both kinds. The second is over the limit of each.
fn two_bursts(rig: &mut Rig, at: Duration) {
    for level in [AWAY_DB, FLOOR_DB, AWAY_DB, FLOOR_DB] {
        rig.at(at, level, level);
    }
}

#[test]
fn a_summary_tells_the_jumps_of_both_kinds_that_got_no_line() {
    let mut rig = Rig::started();
    two_bursts(&mut rig, just_less(HEALTH_SUMMARY_INTERVAL));
    let next = HEALTH_SUMMARY_INTERVAL;
    assert_eq!(rig.at(next, FLOOR_DB, FLOOR_DB), [summary(4)]);
    assert_eq!(rig.at(next * 2, FLOOR_DB, FLOOR_DB), [summary(0)]);
}

#[test]
fn a_stop_has_a_line_if_a_block_or_a_jump_is_still_untold() {
    let mut rig = Rig::started();
    let stop = |rig: &mut Rig, untold| rig.0.stop(untold, None).map(no_range);
    assert_eq!(stop(&mut rig, false), None);
    assert_eq!(stop(&mut rig, true), Some(no_jump("stop", 0)));
    two_bursts(&mut rig, TICK);
    assert_eq!(stop(&mut rig, false), Some(no_jump("stop", 4)));
}

/// The first levels after a change of center can still be those of the
/// one before, also if they are in a summary.
#[test]
fn after_a_change_of_center_the_second_levels_are_the_wideband_reference() {
    for first in [TICK, HEALTH_SUMMARY_INTERVAL] {
        let mut rig = Rig::started();
        rig.0.center_changed();
        assert_eq!(
            rig.at(first, FLOOR_DB, FLOOR_DB).len(),
            usize::from(first > TICK)
        );
        assert_eq!(rig.at(first, AWAY_DB, FLOOR_DB), []);
        assert_eq!(
            rig.at(first, FLOOR_DB, FLOOR_DB),
            [jump("wideband", AWAY_DB, FLOOR_DB)]
        );
    }
}

/// Another channel on the same center is no news for the wideband level.
#[test]
fn a_change_of_channel_or_center_moves_the_references_of_its_own_kind_only() {
    let mut rig = Rig::started();
    rig.0.channel_changed();
    assert_eq!(
        rig.at(TICK, AWAY_DB, AWAY_DB),
        [jump("wideband", FLOOR_DB, AWAY_DB)]
    );
    rig.0.center_changed();
    assert_eq!(
        rig.at(TICK, FLOOR_DB, FLOOR_DB),
        [jump("measured", AWAY_DB, FLOOR_DB)]
    );
}

#[test]
fn a_summary_and_a_stop_have_the_range_of_the_wideband_level_since_the_last_summary() {
    const LOW_DB: f32 = FLOOR_DB - HEALTH_JUMP_DB;
    const HIGH_DB: f32 = AWAY_DB + HEALTH_JUMP_DB;
    let mut rig = Rig::started();
    // It goes on over a change of center and over a jump line, which
    // does not have it.
    rig.0.center_changed();
    assert_eq!(rig.range(TICK, HIGH_DB), None);
    rig.0.center_changed();
    assert_eq!(rig.range(TICK, LOW_DB), None);
    assert_eq!(rig.range(TICK, FLOOR_DB), None);
    assert_eq!(rig.range(TICK, AWAY_DB), Some([None; 2]));
    let next = HEALTH_SUMMARY_INTERVAL;
    assert_eq!(
        rig.range(next, AWAY_DB),
        Some([Some(LOW_DB), Some(HIGH_DB)])
    );
    // A new one starts after the summary.
    assert_eq!(rig.range(next * 2, AWAY_DB), Some([Some(AWAY_DB); 2]));
    rig.range(next * 2, AWAY_DB);
    let stop = rig.0.stop(true, Some(FLOOR_DB)).expect("a line");
    let range = [stop.wideband_min_db, stop.wideband_max_db];
    assert_eq!(range, [Some(FLOOR_DB), Some(AWAY_DB)]);
}

#[test]
fn a_level_counts_from_its_first_value_and_keeps_its_reference_while_it_is_absent() {
    let mut rig = Rig(HealthLog::default(), Instant::now());
    let mut threshold = |after, threshold_db| {
        let still = levels(FLOOR_DB, FLOOR_DB);
        rig.see(
            after,
            HealthLevels {
                threshold_db,
                ..still
            },
        )
    };
    assert_eq!(threshold(TICK, None), [summary(0)]);
    assert_eq!(threshold(TICK, Some(FLOOR_DB)), []);
    assert_eq!(threshold(TICK, None), []);
    assert_eq!(
        threshold(TICK, Some(AWAY_DB)),
        [jump("threshold", FLOOR_DB, AWAY_DB)]
    );
    // Also over a summary that has no value for it.
    let next = TICK + HEALTH_SUMMARY_INTERVAL;
    assert_eq!(threshold(next, None), [summary(0)]);
    assert_eq!(
        threshold(next, Some(FLOOR_DB)),
        [jump("threshold", AWAY_DB, FLOOR_DB)]
    );
}
