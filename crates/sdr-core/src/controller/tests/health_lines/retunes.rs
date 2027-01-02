//! What a change of the center, of the channel or of both does to the lines.
use super::stretches::{LOUDEST, LOUDEST_DB, limited};
use super::wideband::is_near;
use super::*;

const OFFSET_HZ: f64 = 100_000.0;
/// So far below home that the offset leads back to it.
const BELOW_HZ: f64 = DEFAULT_CENTER_FREQ - OFFSET_HZ;
const BELOW: &str = "99900000";
/// Rounds up to 25 kHz.
const UNEVEN_OFFSET_HZ: f64 = 24_999.6;
/// The offset of a Doppler correction, and of the ones after it.
const DOPPLER_HZ: [f64; 3] = [20.0, 40.0, 60.0];
const NARROW_FM_HZ: f64 = 12_500.0;
const FREQUENCIES: [&str; 3] = ["freq_hz", "center_hz", "peak_center_hz"];

#[test]
fn a_line_has_the_tuned_frequency_in_whole_hertz() {
    let mut session = Session::quiet();
    session.command(UiToDsp::SetVfoOffset(UNEVEN_OFFSET_HZ));
    assert_eq!(session.first_line().field("freq_hz"), Some("100025000"));
}

/// The first look after a hop can still have the channel before, from the
/// queue of the source. So the second one is the reference.
#[test]
fn a_retune_is_no_jump_and_the_next_one_counts_from_the_second_look() {
    let mut session = Session::quiet();
    let lines = health_lines(|| {
        session.block();
        session.next(QUIET);
        session.tune(AWAY_HZ);
        // The first of these starts the period of the first look.
        for amplitude in [QUIET, QUIET, LOUD, QUIET] {
            session.next(amplitude);
        }
    });
    assert_eq!(reasons(&lines), ["summary", "jump"]);
    assert_eq!(lines[0].field("freq_hz"), Some(HOME));
    assert_eq!(lines[1].field("freq_hz"), Some(AWAY));
    assert_level(&lines[1], "from_db", LOUD_DB);
}

/// The blocks before a retune are a look of their own, on their channel.
#[test]
fn a_burst_just_before_a_retune_is_logged_with_the_channel_it_was_on() {
    let mut session = Session::quiet();
    let jump = only(
        health_lines(|| {
            session.block();
            wait(MOMENT);
            AMPLITUDE.set(LOUD);
            session.block();
            wait(MOMENT);
            AMPLITUDE.set(QUIET);
            session.tune(AWAY_HZ);
            session.block();
        })
        .split_off(1),
    );
    assert_eq!(
        values(&jump, ["reason", "freq_hz"]),
        ["jump", HOME].map(Some)
    );
    assert_level(&jump, "wideband_db", LOUD_DB);
}

#[test]
fn a_peak_from_another_center_is_told_with_its_frequency() {
    let mut session = limited();
    health_lines(|| session.next(LOUDEST));
    AMPLITUDE.set(QUIET);
    session.tune(AWAY_HZ);
    let rest = HEALTH_SUMMARY_INTERVAL.saturating_sub(HEALTH_MEASURE_INTERVAL * 3);
    let summary = only(health_lines(|| session.play(rest)));
    assert_eq!(values(&summary, FREQUENCIES), [AWAY, AWAY, HOME].map(Some));
    assert_level(&summary, "wideband_peak_db", LOUDEST_DB);
    // The burst was over the limit. The retune does not forget it.
    assert_eq!(summary.field("suppressed"), Some("1"));
}

/// The tuned channel is the same one, on another center.
#[test]
fn a_line_has_the_center_beside_the_tuned_frequency() {
    let mut session = limited();
    health_lines(|| session.next(LOUDEST));
    session.tune(BELOW_HZ);
    session.command(UiToDsp::SetVfoOffset(OFFSET_HZ));
    let line = only(health_lines(|| {
        session.next(QUIET);
        stop_source(&mut session.state, &session.tx, Ended::StopCommand);
    }));
    assert_eq!(values(&line, FREQUENCIES), [HOME, BELOW, HOME].map(Some));
}

/// Doppler tracking moves the offset up to four times a second. The raw IQ
/// is the same, so a step in it is still told.
#[test]
fn a_new_offset_hides_no_jump_of_the_wideband_level() {
    let mut session = Session::quiet();
    let lines = health_lines(|| {
        session.block();
        session.next(QUIET);
        for (offset_hz, amplitude) in DOPPLER_HZ.into_iter().zip([LOUD, LOUD, QUIET]) {
            session.command(UiToDsp::SetVfoOffset(offset_hz));
            session.next(amplitude);
        }
    });
    assert_eq!(reasons(&lines), ["summary", "jump", "jump"]);
    let tuned: Vec<_> = lines.iter().map(|line| line.field("freq_hz")).collect();
    let [first, _, last] = DOPPLER_HZ.map(|hz| format!("{:.0}", DEFAULT_CENTER_FREQ + hz));
    assert_eq!(tuned, [HOME, &first, &last].map(Some));
}

/// The peak is one of the whole input, so its frequency is the center.
#[test]
fn a_peak_from_another_offset_has_no_frequency_of_its_own() {
    let mut session = limited();
    health_lines(|| session.next(LOUDEST));
    AMPLITUDE.set(QUIET);
    session.command(UiToDsp::SetVfoOffset(OFFSET_HZ));
    let rest = HEALTH_SUMMARY_INTERVAL.saturating_sub(HEALTH_MEASURE_INTERVAL * 3);
    let summary = only(health_lines(|| session.play(rest)));
    assert_eq!(
        values(&summary, FREQUENCIES),
        [Some("100100000"), Some(HOME), None]
    );
    assert_level(&summary, "wideband_peak_db", LOUDEST_DB);
}

/// The tone is in the first channel and not in the second.
#[test]
fn a_new_offset_is_no_jump_of_the_channel_level() {
    let mut session = Session::quiet();
    session.command(UiToDsp::SetSquelch(THRESHOLD_DB));
    session.command(UiToDsp::SetSquelchEnabled(true));
    // The channel filter fills up in the first block.
    session.block();
    let before = number(&session.first_line(), "measured_db");
    let lines = health_lines(|| {
        session.command(UiToDsp::SetVfoOffset(OFFSET_HZ));
        session.next(QUIET);
    });
    assert!(lines.is_empty(), "{lines:?}");
    let after = number(&session.next_summary(), "measured_db");
    assert!(before - after > f64::from(diag::HEALTH_JUMP_DB), "{after}");
}

/// Retune, then only blocks that cannot be measured, then stop.
#[test]
fn a_stop_line_has_no_level_of_the_channel_before() {
    let mut session = Session::quiet();
    session.first_line();
    session.tune(AWAY_HZ);
    let line = only(health_lines(|| {
        session.next(f32::NAN);
        stop_source(&mut session.state, &session.tx, Ended::StopCommand);
    }));
    assert_eq!(
        values(&line, ["reason", "freq_hz"]),
        ["stop", AWAY].map(Some)
    );
    let names = [
        "wideband_db",
        "wideband_min_db",
        "wideband_max_db",
        "wideband_peak_db",
    ];
    assert_eq!(values(&line, names), [None; 4]);
}

/// A scan can leave each channel before a measuring interval is over.
#[test]
fn a_fast_scan_still_has_its_summaries() {
    let mut session = Session::quiet();
    let end = ELAPSED.get() + HEALTH_SUMMARY_INTERVAL + HEALTH_MEASURE_INTERVAL;
    let lines = health_lines(|| {
        for center_hz in [AWAY_HZ, DEFAULT_CENTER_FREQ].into_iter().cycle() {
            if ELAPSED.get() >= end {
                break;
            }
            session.tune(center_hz);
            session.block();
            wait(HEALTH_MEASURE_INTERVAL / 2);
        }
    });
    assert_eq!(reasons(&lines), ["summary", "summary"]);
}

fn scanned(center_hz: &str) -> sdr_scanner::ScannerChannel {
    sdr_scanner::ScannerChannel {
        key: sdr_scanner::ChannelKey {
            name: center_hz.into(),
            frequency_hz: center_hz.parse().expect("whole hertz"),
        },
        demod_mode: DemodMode::Nfm,
        bandwidth: NARROW_FM_HZ,
        ctcss: None,
        voice_squelch: None,
        priority: 0,
        dwell_ms: sdr_scanner::DEFAULT_DWELL_MS,
        hang_ms: sdr_scanner::DEFAULT_HANG_MS,
    }
}

/// Plays a scan of two channels, a quiet one at home and a loud one away.
/// `gain` is a factor on both. Returns the lines about the wideband level.
fn scan(session: &mut Session, gain: f32, goes_on: impl Fn(&Session) -> bool) -> Vec<LogLine> {
    let mut lines = health_lines(|| {
        while goes_on(session) {
            let away = session.state.center_freq > DEFAULT_CENTER_FREQ;
            session.next(gain * if away { LOUD } else { QUIET });
        }
    });
    lines.retain(|line| !matches!(line.field("moved"), Some("measured" | "threshold")));
    lines
}

/// No jump is told across channels. A lasting change of the receiver shows
/// in the range of the summaries.
#[test]
fn a_change_of_the_receiver_during_a_scan_moves_the_range_of_the_summaries() {
    const GAIN: f32 = 10.0;
    const GAIN_DB: f64 = 20.0;
    let mut session = Session::quiet();
    session.command(UiToDsp::SetSquelch(0.0));
    session.command(UiToDsp::SetSquelchEnabled(true));
    session.command(UiToDsp::UpdateScannerChannels(
        [HOME, AWAY].map(scanned).to_vec(),
    ));
    session.command(UiToDsp::SetScannerEnabled(true));

    let start = ELAPSED.get();
    let mut lines = scan(&mut session, 1.0, |_| {
        ELAPSED.get() < start + HEALTH_SUMMARY_INTERVAL * 2
    });
    // The gain changes together with the channel.
    let here = session.state.center_freq;
    lines.extend(scan(&mut session, 1.0, |session| {
        session.state.center_freq.to_bits() == here.to_bits()
    }));
    let change = ELAPSED.get();
    lines.extend(scan(&mut session, GAIN, |_| {
        ELAPSED.get() < change + HEALTH_SUMMARY_INTERVAL * 2
    }));

    assert!(
        lines
            .iter()
            .all(|line| line.field("reason") == Some("summary")),
        "{lines:?}"
    );
    let range = |line| ["wideband_min_db", "wideband_max_db"].map(|name| number(line, name));
    let ranges: Vec<_> = lines.iter().map(range).collect();
    let near = |[min, max]: [f64; 2], gain_db| {
        is_near(Some(min), QUIET_DB + gain_db) && is_near(Some(max), LOUD_DB + gain_db)
    };
    assert!(near(ranges[1], 0.0), "{ranges:?}");
    assert!(near(*ranges.last().unwrap(), GAIN_DB), "{ranges:?}");
}
