//! What the scanner's lines cost: nothing when nobody listens, and a bounded
//! size otherwise.
use super::*;

/// The window of the limits.
const WINDOW: Duration = Duration::from_secs(1);

thread_local! {
    static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static NOW: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
}

/// A clock that only the test moves.
fn still_clock() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now) + NOW.get()
}

fn counting_clock() -> Instant {
    READS.set(READS.get() + 1);
    Instant::now()
}

#[test]
fn no_time_is_read_and_no_reason_is_asked_for_a_scan_line_when_debug_is_off() {
    let mut scan = Scan::start(SourceType::Airspy, BLOCK).warm();
    scan.rig.state.clock = counting_clock;
    let start = scan.cursor.load(Ordering::Relaxed);
    capture("info", || {
        scan.transmit(OFFSET, replay::Modulation::Steady(VOICE_HZ), 1);
        scan.leave_channel(150);
        scan.rotate(SHORTEST_VISIT);
        assert_eq!(scan.known(), 2);
        let reason = || unreachable!("the reason is asked for a line only");
        scanner::quiet_levels::clear(&mut scan.rig.state, reason);
        scan.rig.command(UiToDsp::SetScannerEnabled(false));
    });
    // The count of lost samples asks for the time with each block.
    let blocks = (scan.cursor.load(Ordering::Relaxed) - start) / BLOCK;
    assert!(blocks > 0);
    assert_eq!(READS.get(), blocks);
}

/// What was known when the lines were switched off is not true later.
#[test]
fn a_log_that_is_switched_on_during_a_scan_starts_with_the_next_visit() {
    let mut scan = two_channels();
    logged(|| scan.scan());
    capture("info", || scan.rotate(SETTLING_VISIT));
    let lines = logged(|| {
        scan.leave_channel(SHORTEST_VISIT);
        scan.leave_channel(SHORTEST_VISIT);
    });
    let expected = format!("visit {SECOND} {QUIET_VISIT}");
    assert_eq!(told(&lines, &["freq_hz", "visit_ms"]), [expected]);
}

/// A scan that waits on a quiet channel, with a clock that stands still.
fn waiting() -> Scan {
    let mut scan = warm(two_channels());
    scan.rig.state.clock = still_clock;
    scan.read_until(SHORTEST_VISIT, |scan| {
        scan.state() == ScannerState::Dwelling
    });
    scan
}

/// Opens and closes the gate, as a weak carrier can with each block.
fn flicker(scan: &mut Scan, edges: usize) {
    for n in 0..edges {
        scanner::deliver_carrier(&mut scan.rig.state, &scan.rig.tx, n % 2 == 0);
    }
}

fn tick(scan: &mut Scan) {
    scanner::sample_tick(&mut scan.rig.state, &scan.rig.tx, 1);
}

#[test]
fn a_flickering_carrier_is_limited_and_ends_with_its_last_state() {
    const EDGES: usize = 101;
    let mut scan = waiting();
    let lines = logged(|| {
        flicker(&mut scan, EDGES);
        tick(&mut scan);
        NOW.set(NOW.get() + WINDOW);
        tick(&mut scan);
        tick(&mut scan);
    });
    let of_burst = MAX_STATE_LINES as usize;
    assert_eq!(lines.len(), of_burst + 1, "{lines:?}");
    let text = told(&lines, &["state", "reason", "suppressed"]);
    assert_eq!(text[0], "state listening opened 0");
    assert_eq!(text[of_burst - 1], "state listening reply 0");
    // One of those held back is this line.
    let never = EDGES - of_burst - 1;
    assert_eq!(text[of_burst], format!("state listening reply {never}"));
}

#[test]
fn a_state_that_was_held_back_keeps_the_levels_of_its_block() {
    const LEVELS: [&str; 3] = ["measured_db", "threshold_db", "noise_floor_db"];
    let mut scan = waiting();
    let lines = logged(|| {
        flicker(&mut scan, 21);
        let before = scan.rig.state.radio.if_chain().squelch_diagnostic();
        scan.transmit(OFFSET, replay::Modulation::Steady(VOICE_HZ), 1);
        read_block(&mut scan.rig);
        let now = scan.rig.state.radio.if_chain().squelch_diagnostic();
        assert!(now.last_measured_db > before.last_measured_db + 20.0);
        NOW.set(NOW.get() + WINDOW);
        tick(&mut scan);
    });
    let lines = only(lines, "state");
    assert_eq!(lines.len(), MAX_STATE_LINES as usize + 1);
    // The gate was opened and closed within one block.
    let levels = told(&lines, &LEVELS);
    assert_eq!(levels[lines.len() - 1], levels[0]);
}

#[test]
fn a_state_that_was_held_back_is_dropped_with_its_visit() {
    let mut scan = waiting();
    let lines = logged(|| {
        flicker(&mut scan, 20);
        scan.lock_out(OFFSET);
        NOW.set(NOW.get() + WINDOW);
        tick(&mut scan);
    });
    assert_eq!(only(lines, "state").len(), MAX_STATE_LINES as usize);
}

/// A rotation of two channels takes a quarter of a second.
#[test]
fn a_short_list_gets_one_rotation_line_in_a_second() {
    const ROTATIONS: usize = 24;
    let mut scan = warm(two_channels());
    let lines = logged(|| {
        for _ in 0..ROTATIONS {
            scan.rotate(SHORTEST_VISIT);
        }
    });
    // The first one counts those of the scan before.
    let suppressed: Vec<_> = only(lines, "rotation")
        .iter()
        .map(|line| number(line, "suppressed"))
        .collect();
    assert_eq!(suppressed, [3.0; 6]);
}

/// The length of a line as the app writes it to a file without colors.
fn bytes(line: &LogLine) -> usize {
    const HEAD: &str = "2027-01-01T21:06:20.123456Z DEBUG diag::scan: ";
    const LINE_END: usize = 1;
    let of_field = |(name, value): &(&str, String)| {
        let bare = value.parse::<f64>().is_ok() || value.parse::<bool>().is_ok();
        let quotes = if bare { 0 } else { 2 };
        " =".len() + name.len() + value.len() + quotes
    };
    let fields: usize = line.fields.iter().map(of_field).sum();
    HEAD.len() + line.message.len() + fields + LINE_END
}

/// The visits of a scan that hears nothing and hops without a delay, and a
/// rotation line in each second.
#[test]
fn an_hour_of_a_fast_scan_stays_under_its_size() {
    const MS_PER_HOUR: usize = 3_600_000;
    const SECONDS_PER_HOUR: usize = 3_600;
    /// The dwell, and the bytes in an hour.
    const DEFAULT: (u32, usize) = (sdr_scanner::DEFAULT_DWELL_MS, 5_500_000);
    const SHORTEST: (u32, usize) = (sdr_scanner::DWELL_MIN_MS, 8_500_000);
    let mut scan = warm(two_channels());
    let lines = logged(|| {
        for _ in 0..8 {
            scan.rotate(SHORTEST_VISIT);
        }
    });
    let longest = |message| {
        let lines = only(lines.clone(), message);
        lines.iter().map(bytes).max().unwrap()
    };
    for (dwell_ms, most) in [DEFAULT, SHORTEST] {
        let visits = MS_PER_HOUR / (sdr_scanner::SETTLE_MS + dwell_ms) as usize;
        let per_hour = visits * longest("visit") + SECONDS_PER_HOUR * longest("rotation");
        assert!(per_hour < most, "{dwell_ms} ms: {per_hour}");
        // The bound says something.
        assert!(per_hour > most / 10 * 8, "{dwell_ms} ms: {per_hour}");
    }
}
