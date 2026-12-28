use super::*;
use sdr_scanner::range::sweep::{Phase, Status};
use sdr_transcription::TranscriptChannel;
use std::sync::Arc;

const LOW: u64 = 150_000_000;
const HIGH: u64 = LOW + 12_500;
const V: Visit = Visit {
    session: 1,
    serial: 0,
    window: 0,
};

fn time(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn target(frequency_hz: u64, first_end_sample: u64) -> Target {
    Target {
        visit: V,
        frequency_hz,
        first_end_sample,
    }
}

fn begin(h: &mut History, t: Target, seconds: u64) {
    let hit = RangeHit {
        target: t,
        start_sample: t.first_end_sample - 10,
        mode: DemodMode::Nfm,
        bandwidth_hz: 12_500,
        transcript: Arc::new(TranscriptChannel {
            name: "unrelated label".into(),
            frequency_hz: t.frequency_hz,
            switched_at: time(seconds),
        }),
    };
    h.observe(t.visit, &Event::HitStarted(hit), None);
}

fn end(h: &mut History, t: Target, samples: u64, last_open: u64, peak: f32) {
    h.observe(
        t.visit,
        &Event::HitEnded {
            target: t,
            active_samples: samples,
            last_open_sample: last_open,
            end_sample: last_open + 500,
            peak_if_dbfs: Some(peak),
            tones: crate::messages::RangeTones::default(),
            interrupted: false,
        },
        None,
    );
}

fn open() -> History {
    let mut history = History::default();
    history.window(V, 1000.0, None);
    history
}

#[test]
fn replies_in_hang_credit_only_open_samples_and_identify_the_last_signal() {
    let mut h = open();
    let t = target(HIGH, 110);
    begin(&mut h, t, 7);
    let progress = RangeProgress {
        target: t,
        active_samples: 200,
        last_open_sample: 300,
        peak_if_dbfs: Some(-54.0),
        tones: crate::messages::RangeTones::default(),
    };
    h.progress(progress);
    h.progress(progress);
    let status = Status {
        visit: V,
        phase: Phase::Waiting,
        held: false,
        target: Some(t),
    };
    h.observe(V, &Event::Status(status), None);
    assert_eq!(h.rows[&HIGH].active, Duration::from_millis(200));
    begin(&mut h, t, 8); // duplicate opening, including the same call ID
    end(&mut h, t, 350, 750, -41.0);
    end(&mut h, t, 350, 750, -41.0);
    h.progress(progress);
    let row = h.rows[&HIGH];
    assert_eq!(row.calls, 1);
    assert_eq!(row.first, time(7));
    assert_eq!(row.last, time(7) + Duration::from_millis(650));
    assert_eq!(row.active, Duration::from_millis(350));
    assert_eq!(row.peak_if_dbfs, Some(-41.0));
    assert!(!row.interrupted && !h.incomplete);
    let next = target(HIGH, 2010);
    begin(&mut h, next, 9);
    end(&mut h, next, 100, 2100, -45.0);
    let row = h.rows[&HIGH];
    assert_eq!(row.first, time(7));
    assert_eq!(row.last, time(9) + Duration::from_millis(100));
    assert_eq!(row.calls, 2);
    assert_eq!(row.active, Duration::from_millis(450));
    assert_eq!(row.peak_if_dbfs, Some(-41.0));
}

fn burst(h: &mut History, hz: u64, ordinal: u64) {
    let t = target(hz, ordinal * 1000 + 10);
    begin(h, t, ordinal);
    end(h, t, 10, t.first_end_sample, -52.0);
}

#[test]
fn stable_sort_and_immutable_selection_do_not_follow_the_last_call() {
    let mut h = open();
    burst(&mut h, LOW, 1);
    let selected = h.rows[&LOW].station;
    h.selected = Some(selected);
    burst(&mut h, HIGH, 2);
    assert_eq!(h.rows()[0].station.frequency_hz, HIGH);
    h.sort = Sort::Calls;
    assert_eq!(h.rows()[0].station.frequency_hz, LOW);
    burst(&mut h, HIGH, 3);
    assert_eq!(h.rows()[0].station.frequency_hz, HIGH);
    h.sort = Sort::Frequency;
    assert_eq!(h.rows()[0].station, selected);
    assert_eq!(
        h.selected_row().map(|r| r.station),
        Some(Station {
            frequency_hz: LOW,
            mode: DemodMode::Nfm,
            bandwidth_hz: 12_500
        })
    );
}

#[test]
fn clear_during_hold_ignores_late_totals_and_the_same_start_id() {
    let mut h = open();
    let t = target(LOW, 10);
    begin(&mut h, t, 4);
    h.observe(
        V,
        &Event::Status(Status {
            visit: V,
            phase: Phase::Listening,
            held: true,
            target: Some(t),
        }),
        None,
    );
    h.clear();
    begin(&mut h, t, 4);
    end(&mut h, t, 200, 200, -22.0);
    assert!(h.rows().is_empty() && !h.incomplete);
    burst(&mut h, LOW, 5);
    assert_eq!(h.rows[&LOW].calls, 1);
}

#[test]
fn interrupted_or_missing_visit_keeps_only_confirmed_partial_time() {
    let mut h = open();
    let t = target(LOW, 110);
    begin(&mut h, t, 4);
    h.progress(RangeProgress {
        target: t,
        active_samples: 150,
        last_open_sample: 250,
        peak_if_dbfs: Some(-56.0),
        tones: crate::messages::RangeTones::default(),
    });
    let next = Visit {
        serial: 2,
        window: 1,
        ..V
    };
    h.window(next, 2000.0, None);
    end(&mut h, t, 300, 400, -41.0);
    assert!(h.incomplete && h.rows[&LOW].interrupted);
    assert_eq!(h.rows[&LOW].active, Duration::from_millis(150));
    let later = Target {
        visit: next,
        ..target(HIGH, 10)
    };
    begin(&mut h, later, 10);
    end(&mut h, later, 200, 200, -44.0);
    assert_eq!(h.rows[&HIGH].active, Duration::from_millis(100));
    assert!(!h.rows[&HIGH].interrupted);
}

#[test]
fn refused_start_preserves_results_and_stale_visits_cannot_revive_them() {
    let mut h = open();
    burst(&mut h, HIGH, 1);
    h.finish(1, false);
    let next = Visit { session: 2, ..V };
    h.observe(next, &Event::Rejected("busy".into()), None);
    h.finish(2, true);
    assert_eq!(h.rows.len(), 1);
    assert!(!h.incomplete);
    h.window(next, 1000.0, None);
    h.window(V, 1000.0, None);
    burst(&mut h, LOW, 4);
    assert!(h.rows.is_empty());
    h.finish(2, true);
    assert!(h.incomplete);
}

#[test]
fn automatic_resume_preserves_prior_calls_without_crediting_the_pass() {
    let mut h = open();
    burst(&mut h, HIGH, 1);
    h.finish(1, false);
    let v = Visit { session: 2, ..V };
    h.window(v, 1000.0, Some(1));
    let t = Target {
        visit: v,
        ..target(HIGH, 10)
    };
    begin(&mut h, t, 1000);
    end(&mut h, t, 10, 10, -45.0);
    assert_eq!(h.rows[&HIGH].calls, 2);
    assert_eq!(h.rows[&HIGH].active, Duration::from_millis(20));
    assert!(!h.incomplete);
}

fn full_history() -> History {
    let mut h = open();
    for n in 0..LIMIT as u64 {
        burst(&mut h, LOW + n * 12_500, n);
    }
    assert!(!h.evicted);
    h
}

#[test]
fn limit_evicts_the_least_recent_frequency_and_releases_its_selection() {
    let mut h = full_history();
    h.selected = Some(h.rows[&HIGH].station);
    burst(&mut h, LOW, LIMIT as u64);
    burst(&mut h, LOW + LIMIT as u64 * 12_500, LIMIT as u64 + 1);
    assert!(h.evicted && h.selected.is_none());
    assert_eq!(h.rows.len(), LIMIT);
    assert!(!h.rows.contains_key(&HIGH));
    assert_eq!(h.rows[&LOW].calls, 2);
    h.clear();
    assert!(!h.evicted);
}

#[test]
fn refreshing_a_selected_frequency_at_capacity_keeps_it_through_eviction() {
    let mut h = full_history();
    h.selected = Some(h.rows[&LOW].station);
    burst(&mut h, LOW, LIMIT as u64);
    assert!(!h.evicted && h.rows.contains_key(&HIGH));
    let newest = LOW + LIMIT as u64 * 12_500;
    burst(&mut h, newest, LIMIT as u64 + 1);
    assert!(h.evicted && !h.rows.contains_key(&HIGH));
    assert!(h.rows.contains_key(&newest));
    assert_eq!(h.rows.len(), LIMIT);
    assert_eq!(h.selected_row(), Some(h.rows[&LOW]));
    assert_eq!(h.rows[&LOW].calls, 2);
}

#[test]
fn invalid_rates_keep_earlier_rows_and_never_invent_measurements() {
    for rate in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut h = open();
        burst(&mut h, LOW, 1);
        let prior = h.rows[&LOW];
        let visit = Visit { serial: 1, ..V };
        h.window(visit, rate, None);
        assert!(h.incomplete, "rate {rate}");
        let t = Target {
            visit,
            ..target(HIGH, 10)
        };
        begin(&mut h, t, 2);
        end(&mut h, t, 100, 100, -40.0);
        assert_eq!(h.rows[&LOW], prior);
        let row = h.rows[&HIGH];
        assert!(row.interrupted && h.incomplete);
        assert_eq!(row.calls, 1);
        assert_eq!(row.active, Duration::ZERO);
        assert_eq!(row.peak_if_dbfs, None);
        assert_eq!(row.last, time(2));
    }
}

#[test]
fn missing_initial_visit_marks_history_incomplete_but_keeps_confirmed_calls() {
    let mut h = History::default();
    let visit = Visit { serial: 3, ..V };
    h.window(visit, 1000.0, None);
    assert!(h.incomplete && h.rows.is_empty());
    let t = Target {
        visit,
        ..target(LOW, 10)
    };
    begin(&mut h, t, 2);
    end(&mut h, t, 100, 100, -40.0);
    let row = h.rows[&LOW];
    assert!(h.incomplete && !row.interrupted);
    assert_eq!(row.calls, 1);
    assert_eq!(row.active, Duration::from_millis(100));
    assert_eq!(row.peak_if_dbfs, Some(-40.0));
}

#[test]
fn regressing_cumulative_totals_cannot_overwrite_confirmed_measurements() {
    let mut h = open();
    let t = target(LOW, 10);
    begin(&mut h, t, 1);
    let progress = RangeProgress {
        target: t,
        active_samples: 125,
        last_open_sample: 200,
        peak_if_dbfs: Some(-40.0),
        tones: crate::messages::RangeTones::default(),
    };
    h.progress(progress);
    let prior = h.rows[&LOW];
    h.progress(RangeProgress {
        active_samples: 150,
        last_open_sample: 180,
        peak_if_dbfs: Some(-20.0),
        ..progress
    });
    assert_eq!(h.rows[&LOW], prior);
    end(&mut h, t, 100, 250, -21.0);
    assert!(h.incomplete);
    assert_eq!(
        h.rows[&LOW],
        Summary {
            interrupted: true,
            ..prior
        }
    );
}

#[test]
fn invalid_totals_and_absent_or_nonfinite_levels_never_invent_measurements() {
    let mut h = open();
    let t = target(LOW, 10);
    begin(&mut h, t, 0);
    end(&mut h, t, 50, 10, -40.0);
    assert!(h.incomplete && h.rows[&LOW].interrupted);
    assert_eq!(h.rows[&LOW].active, Duration::ZERO);
    assert_eq!(h.rows[&LOW].peak_if_dbfs, None);
    let t = target(HIGH, 1010);
    begin(&mut h, t, 1);
    end(&mut h, t, 50, 1050, f32::NAN);
    assert_eq!(h.rows[&HIGH].peak_if_dbfs, None);
    assert_eq!(h.rows[&HIGH].active, Duration::from_millis(50));
}

#[test]
fn an_operator_stop_marks_the_interrupted_observation_and_keeps_its_totals() {
    let mut h = open();
    let t = target(LOW, 10);
    begin(&mut h, t, 1);
    h.observe(
        V,
        &Event::HitEnded {
            target: t,
            active_samples: 125,
            last_open_sample: 475,
            end_sample: 500,
            peak_if_dbfs: Some(-38.0),
            tones: crate::messages::RangeTones::default(),
            interrupted: true,
        },
        None,
    );
    h.finish(1, false);
    let row = h.rows[&LOW];
    assert_eq!(row.active, Duration::from_millis(125));
    assert_eq!(row.last, time(1) + Duration::from_millis(475));
    assert_eq!(row.peak_if_dbfs, Some(-38.0));
    assert!(row.interrupted && !h.incomplete);
}

#[test]
fn tone_is_bound_to_the_latest_target_and_conflicts_survive_coalescing() {
    let mut h = open();
    let first = target(LOW, 10);
    let other = target(HIGH, 2010);
    let next = target(LOW, 4010);
    let measured = |t: Target, hz| {
        let value =
            CtcssReading::Tone(sdr_dsp::tone_detect::CtcssTone::from_hz(hz).expect("valid tone"));
        RangeProgress {
            target: t,
            active_samples: 1500,
            last_open_sample: t.first_end_sample + 1500,
            peak_if_dbfs: None,
            tones: RangeTones {
                latest: value,
                observed: value,
            },
        }
    };
    begin(&mut h, first, 1);
    let a = measured(first, 100.0);
    h.progress(a);
    assert_eq!(h.tone_for(first), a.tones.latest);
    h.end(a, 1600, false);
    begin(&mut h, other, 3);
    h.progress(a);
    assert_eq!(h.tone_for(other), CtcssReading::Unknown);
    let b = measured(other, 123.0);
    h.end(b, 3600, false);
    assert_eq!(h.rows[&HIGH].tone(), b.tones.latest);
    begin(&mut h, next, 5);
    h.progress(a);
    assert_eq!(h.tone_for(next), CtcssReading::Unknown);
    h.end(measured(next, 123.0), 5600, false);
    assert_eq!(h.rows[&LOW].tone(), CtcssReading::Mixed);
    h.clear();
    h.progress(b);
    assert!(h.rows.is_empty());
}
