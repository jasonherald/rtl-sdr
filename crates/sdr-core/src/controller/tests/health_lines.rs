//! The receiver's health lines, from blocks of a test receiver through the
//! real controller. No test sleeps or claims a device.
use super::*;
use crate::messages::{AgcType, AirspyGain};
use sdr_pipeline::source_manager::{IqLoss, IqLossSnapshot};
use sdr_types::diag::{
    self, HEALTH_MEASURE_INTERVAL, HEALTH_SUMMARY_INTERVAL, MAX_JUMP_LINES_PER_WINDOW,
};
use sdr_types::log_capture::{LogLine, capture};
use sdr_types::{DemodMode, SourceError};
use std::cell::Cell;
use std::sync::OnceLock;
use std::time::Instant;

mod retunes;
mod sessions;
mod stretches;
mod wideband;

const DIAGNOSTIC: &str = "info,diag=debug";
const RATE_HZ: f64 = 2_000_000.0;
/// The samples in each turn of the tone, which is about 8 kHz above the
/// center. A block has whole turns, so the tone goes on in the next one.
const SAMPLES_PER_TURN: usize = 256;
const BLOCK_PAIRS: usize = IQ_READ_PAIRS;
/// Amplitudes of -40 dBFS and -20 dBFS.
const QUIET: f32 = 0.01;
const LOUD: f32 = 0.1;
const QUIET_DB: f64 = -40.0;
const LOUD_DB: f64 = -20.0;
/// The tone passes the front end's filters nearly unchanged.
const TOLERANCE_DB: f64 = 0.5;
const THRESHOLD_DB: f32 = -30.0;
const HOME: &str = "100000000";
const AWAY_HZ: f64 = 101_000_000.0;
const AWAY: &str = "101000000";
/// A part of a measuring interval.
const MOMENT: Duration = Duration::from_millis(10);

thread_local! {
    static ELAPSED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static AMPLITUDE: Cell<f32> = const { Cell::new(QUIET) };
    static ENDED: Cell<bool> = const { Cell::new(false) };
    static REFUSES: Cell<bool> = const { Cell::new(false) };
}

/// A clock that only the test moves.
fn clock() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now) + ELAPSED.get()
}

fn wait(time: Duration) {
    ELAPSED.set(ELAPSED.get() + time);
}

/// Has a block, a tone of the thread's amplitude, until the test ends it.
#[derive(Default)]
struct Receiver {
    loss: Option<IqLossSnapshot>,
    segment: Option<u64>,
}

impl Source for Receiver {
    fn name(&self) -> &'static str {
        "test receiver"
    }
    fn start(&mut self) -> Result<(), SourceError> {
        if REFUSES.get() {
            return Err(SourceError::OpenFailed("not there".into()));
        }
        Ok(())
    }
    fn stop(&mut self) -> Result<(), SourceError> {
        Ok(())
    }
    fn tune(&mut self, _: f64) -> Result<(), SourceError> {
        Ok(())
    }
    fn sample_rate(&self) -> f64 {
        RATE_HZ
    }
    fn sample_rates(&self) -> &[f64] {
        &[RATE_HZ]
    }
    fn set_sample_rate(&mut self, _: f64) -> Result<(), SourceError> {
        Ok(())
    }
    fn iq_loss(&self) -> Option<IqLossSnapshot> {
        self.loss
    }
    fn read_segment(&self) -> Option<u64> {
        self.segment
    }
    fn read_samples(
        &mut self,
        out: &mut [Complex],
        _: Duration,
    ) -> Result<ReadOutcome, SourceError> {
        if ENDED.get() {
            return Ok(ReadOutcome::EndOfStream);
        }
        for (n, sample) in out[..BLOCK_PAIRS].iter_mut().enumerate() {
            let turn = (n % SAMPLES_PER_TURN) as f32 / SAMPLES_PER_TURN as f32;
            let (im, re) = (std::f32::consts::TAU * turn).sin_cos();
            *sample = Complex::new(re, im) * AMPLITUDE.get();
        }
        Ok(ReadOutcome::from_count(BLOCK_PAIRS))
    }
    fn set_gain_profile(&mut self, _manual: bool, _gain_tenths: i32) -> Result<(), SourceError> {
        Ok(())
    }
}

struct Session {
    state: DspState,
    tx: mpsc::Sender<DspToUi>,
    _rx: mpsc::Receiver<DspToUi>,
    fft: SharedFftBuffer,
}

impl Session {
    /// Plays `receiver` as a source of the kind given, in NFM with no squelch.
    fn playing(source_type: SourceType, receiver: Receiver) -> Self {
        AMPLITUDE.set(QUIET);
        ENDED.set(false);
        REFUSES.set(false);
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.clock = clock;
        state.sink.offline = true;
        // A session started by command needs no audio server.
        state.sink.slot = AudioSinkSlot::network("127.0.0.1", 0, sdr_types::Protocol::TcpClient);
        state.source_factory = Some(|_| Box::new(Receiver::default()));
        state.source_type = source_type;
        state.source = Some(Box::new(receiver));
        state.running = true;
        state.radio.set_mode(DemodMode::Nfm).unwrap();
        rebuild_vfo(&mut state).unwrap();
        let fft = SharedFftBuffer::new(state.frontend.fft_size());
        Self {
            state,
            tx,
            _rx: rx,
            fft,
        }
    }

    fn quiet() -> Self {
        Self::playing(SourceType::RtlSdr, Receiver::default())
    }

    fn block(&mut self) {
        process_iq_block(&mut self.state, &self.tx, &self.fft);
    }

    fn command(&mut self, command: UiToDsp) {
        handle_command(&mut self.state, &self.tx, command);
    }

    fn tune(&mut self, freq_hz: f64) {
        self.command(UiToDsp::Tune { id: 0, freq_hz });
        assert_eq!(self.state.center_freq.to_bits(), freq_hz.to_bits());
    }

    /// The next block that is measured has this amplitude.
    fn next(&mut self, amplitude: f32) {
        wait(HEALTH_MEASURE_INTERVAL);
        AMPLITUDE.set(amplitude);
        self.block();
    }

    /// The health line of a first block.
    fn first_line(&mut self) -> LogLine {
        only(health_lines(|| self.block()))
    }

    /// Plays on without a pause, one block in each measuring interval.
    fn play(&mut self, time: Duration) {
        let end = ELAPSED.get() + time;
        while ELAPSED.get() < end {
            wait(HEALTH_MEASURE_INTERVAL);
            self.block();
        }
    }

    /// The summary that follows the last one.
    fn next_summary(&mut self) -> LogLine {
        let mut lines = health_lines(|| self.play(HEALTH_SUMMARY_INTERVAL));
        lines.retain(|line| line.field("reason") == Some("summary"));
        only(lines)
    }
}

fn health_lines(run: impl FnOnce()) -> Vec<LogLine> {
    let mut lines = capture(DIAGNOSTIC, run).1;
    lines.retain(|line| line.target == diag::HEALTH);
    lines
}

fn reasons(lines: &[LogLine]) -> Vec<&str> {
    lines
        .iter()
        .filter_map(|line| line.field("reason"))
        .collect()
}

/// The only line of these.
fn only(lines: Vec<LogLine>) -> LogLine {
    let [line] = <[LogLine; 1]>::try_from(lines).expect("one line");
    line
}

fn number(line: &LogLine, name: &str) -> f64 {
    line.field(name).expect(name).parse().expect(name)
}

fn assert_level(line: &LogLine, name: &str, expected: f64) {
    let level = number(line, name);
    assert!((level - expected).abs() < TOLERANCE_DB, "{name}={level}");
}

#[test]
fn a_jump_of_the_receiver_level_is_logged_at_once() {
    let mut session = Session::quiet();
    let lines = health_lines(|| {
        session.block();
        for amplitude in [QUIET, LOUD, LOUD, QUIET] {
            session.next(amplitude);
        }
    });
    assert_eq!(reasons(&lines), ["summary", "jump", "jump"]);
    for (line, level) in lines.iter().zip([QUIET_DB, LOUD_DB, QUIET_DB]) {
        assert_level(line, "wideband_db", level);
    }
    // The last line's peak is from the look before it, which had no line.
    for (line, peak) in lines.iter().zip([QUIET_DB, LOUD_DB, LOUD_DB]) {
        assert_level(line, "wideband_peak_db", peak);
    }
    assert_eq!(values(&lines[0], ["moved", "from_db", "to_db"]), [None; 3]);
    let moves = [(QUIET_DB, LOUD_DB), (LOUD_DB, QUIET_DB)];
    for (line, (from, to)) in lines[1..].iter().zip(moves) {
        assert_eq!(line.field("moved"), Some("wideband"));
        assert_level(line, "from_db", from);
        assert_level(line, "to_db", to);
    }
}

/// Each level counts, not only the wideband one.
#[test]
fn a_jump_of_the_squelch_threshold_alone_is_logged() {
    let mut session = Session::quiet();
    session.state.radio.set_squelch(THRESHOLD_DB);
    session.state.radio.set_squelch_enabled(true);
    let lines = health_lines(|| {
        session.block();
        let moved = THRESHOLD_DB + diag::HEALTH_JUMP_DB;
        session.state.radio.set_squelch(moved);
        session.next(QUIET);
    });
    assert_eq!(reasons(&lines), ["summary", "jump"]);
    let names = ["moved", "from_db", "to_db", "threshold_db"];
    let expected = ["threshold", "-30.0", "-24.0", "-24.0"].map(Some);
    assert_eq!(values(&lines[1], names), expected);
}

#[test]
fn the_health_summary_keeps_its_interval() {
    const SUMMARIES: u32 = 3;
    let mut session = Session::quiet();
    ELAPSED.set(Duration::ZERO);
    let mut at = Vec::new();
    while ELAPSED.get() < HEALTH_SUMMARY_INTERVAL * SUMMARIES {
        let lines = health_lines(|| session.block());
        at.extend(lines.iter().map(|_| ELAPSED.get()));
        wait(HEALTH_MEASURE_INTERVAL);
    }
    let expected: Vec<_> = (0..SUMMARIES)
        .map(|n| HEALTH_SUMMARY_INTERVAL * n)
        .collect();
    assert_eq!(at, expected);
}

#[test]
fn nothing_is_computed_for_a_log_line_when_debug_is_off() {
    for filter in ["info", "info,diag::gate=debug"] {
        let mut session = Session::quiet();
        let ((), lines) = capture(filter, || {
            session.block();
            session.next(LOUD);
        });
        assert!(lines.iter().all(|line| line.target != diag::HEALTH));
        assert_eq!(session.state.health.wideband.blocks, 0, "{filter}");
    }
}

#[test]
fn every_block_is_measured_and_the_levels_are_looked_at_once_in_an_interval() {
    const BLOCKS: u32 = 5;
    let mut session = Session::quiet();
    let lines = health_lines(|| {
        session.block();
        AMPLITUDE.set(LOUD);
        (1..BLOCKS).for_each(|_| session.block());
    });
    // The first block had its own look.
    assert_eq!(session.state.health.wideband.blocks, BLOCKS - 1);
    assert_eq!(reasons(&lines), ["summary"]);
}

/// The burst is a small part of the interval, so the mean moves less than
/// a jump.
#[test]
fn a_burst_one_block_long_between_two_looks_is_logged_with_its_peak() {
    const BLOCKS: u32 = 50;
    let mut session = Session::quiet();
    let lines = health_lines(|| {
        session.block();
        for n in 1..=BLOCKS {
            wait(HEALTH_MEASURE_INTERVAL / BLOCKS);
            AMPLITUDE.set(if n == BLOCKS / 2 { LOUD } else { QUIET });
            session.block();
        }
    });
    assert_eq!(reasons(&lines), ["summary", "jump"]);
    let burst = &lines[1];
    assert_eq!(burst.field("moved"), Some("wideband_peak"));
    assert_level(burst, "from_db", QUIET_DB);
    assert_level(burst, "wideband_peak_db", LOUD_DB);
    let mean = number(burst, "wideband_db");
    let jump = QUIET_DB + f64::from(diag::HEALTH_JUMP_DB);
    assert!((QUIET_DB + 1.0..jump).contains(&mean), "{mean}");
}

#[test]
fn jump_lines_are_limited_and_the_next_line_tells_how_many_were_never_written() {
    let mut session = Session::quiet();
    let lines = health_lines(|| {
        session.block();
        // Back and forth, all within a second.
        for _ in 0..MAX_JUMP_LINES_PER_WINDOW {
            session.next(LOUD);
            session.next(QUIET);
        }
        session.play(Duration::from_secs(1));
        session.next(LOUD);
    });
    let seen: Vec<_> = lines
        .iter()
        .map(|line| ["reason", "suppressed"].map(|name| line.field(name).unwrap()))
        .collect();
    let first = [["summary", "0"], ["jump", "0"], ["jump", "0"]];
    assert_eq!(seen, [&first[..], &[["jump", "2"]]].concat());
}

const CHANNEL: [&str; 3] = ["measured_db", "threshold_db", "noise_floor_db"];
const GAIN: [&str; 4] = ["gain_mode", "gain_db", "gain_index", "gain_step"];
const STREAM: [&str; 3] = ["lost_driver_pairs", "lost_bridge_pairs", "stream_segment"];

fn values<'a, const N: usize>(line: &'a LogLine, names: [&str; N]) -> [Option<&'a str>; N] {
    names.map(|name| line.field(name))
}

#[test]
fn a_value_that_does_not_exist_for_the_source_is_absent_from_the_line() {
    let mut session = Session::playing(SourceType::File, Receiver::default());
    let line = session.first_line();
    assert_eq!(
        (&*line.message, line.level),
        ("receiver health", tracing::Level::DEBUG)
    );
    assert_eq!(values(&line, CHANNEL), [None; 3]);
    assert_eq!(values(&line, GAIN), [None; 4]);
    assert_eq!(values(&line, STREAM), [None; 3]);
    assert_eq!(values(&line, ["mode", "scan"]), [Some("off"), None]);
    assert_level(&line, "wideband_db", QUIET_DB);
    assert_eq!(line.field("rtl_agc"), None);
}

/// `gain_mode` is about the tuner. These two act beside it.
#[test]
fn a_line_tells_the_two_agcs_that_a_manual_tuner_gain_does_not_exclude() {
    let names = ["gain_mode", "rtl_agc", "software_agc"];
    let mut session = Session::quiet();
    let line = session.first_line();
    assert_eq!(values(&line, names), ["manual", "false", "false"].map(Some));
    session.state.rtl.agc_enabled = true;
    session.state.radio.set_software_agc_enabled(true);
    let line = session.next_summary();
    assert_eq!(values(&line, names), ["manual", "true", "true"].map(Some));
}

#[test]
fn a_line_has_what_the_power_squelch_measured_and_compared_with() {
    let mut session = Session::quiet();
    session.state.radio.set_squelch(THRESHOLD_DB);
    session.state.radio.set_squelch_enabled(true);
    // The channel filter fills up in the first block.
    session.block();
    let line = session.first_line();
    assert_level(&line, "measured_db", QUIET_DB);
    let names = ["mode", "threshold_db", "noise_floor_db"];
    assert_eq!(values(&line, names), [Some("manual"), Some("-30.0"), None]);
}

/// While an auto-squelch settles it passes every block: it has a floor,
/// and no threshold yet.
#[test]
fn a_line_has_the_floor_of_an_auto_squelch_and_its_threshold_once_there_is_one() {
    let mut session = Session::quiet();
    session.state.radio.set_auto_squelch_enabled(true);
    let settling = session.first_line();
    assert_eq!(
        values(&settling, ["mode", "threshold_db"]),
        [Some("auto"), None]
    );
    assert!(settling.field("noise_floor_db").is_some());
    for _ in 0..sdr_dsp::noise::NOISE_FLOOR_SETTLE_BLOCKS {
        session.block();
    }
    let settled = session.next_summary();
    assert!(number(&settled, "threshold_db") > number(&settled, "noise_floor_db"));
}

#[test]
fn an_airspy_line_has_its_gain_step_and_the_pairs_lost_in_the_driver_and_the_app() {
    const STEP: u8 = 9;
    let loss = IqLossSnapshot {
        live: IqLoss {
            driver: 30,
            bridge: 4,
        },
        unplaced_driver: 1,
        ..Default::default()
    };
    let receiver = Receiver {
        loss: Some(loss),
        segment: None,
    };
    let mut session = Session::playing(SourceType::Airspy, receiver);
    session.state.gain.airspy = AirspyGain {
        step: STEP,
        agc: AgcType::Software,
    };
    let line = session.first_line();
    assert_eq!(values(&line, GAIN), [Some("manual"), None, None, Some("9")]);
    assert_eq!(values(&line, STREAM), [Some("31"), Some("4"), None]);

    session.state.gain.airspy.agc = AgcType::Hardware;
    let line = session.next_summary();
    assert_eq!(
        values(&line, GAIN),
        [Some("hardware_agc"), None, None, None]
    );
}

#[test]
fn an_rtl_sdr_line_has_its_gain_as_it_was_chosen_and_the_continuity_marker() {
    let receiver = Receiver {
        loss: None,
        segment: Some(7),
    };
    let mut session = Session::playing(SourceType::RtlSdr, receiver);
    session.state.rtl.tuner_gain_tenths_db = 297;
    let line = session.first_line();
    assert_eq!(
        values(&line, GAIN),
        [Some("manual"), Some("29.7"), None, None]
    );
    assert_eq!(values(&line, STREAM), [None, None, Some("7")]);

    session.state.rtl.tuner_gain_index = Some(3);
    let line = session.next_summary();
    assert_eq!(values(&line, GAIN), [Some("manual"), None, Some("3"), None]);

    session.state.rtl.tuner_agc_auto = true;
    let line = session.next_summary();
    assert_eq!(
        values(&line, GAIN),
        [Some("hardware_agc"), None, None, None]
    );
}

/// A sample that is no number gives no level, and a silent block a very
/// low one.
#[test]
fn a_block_has_a_wideband_level_only_if_it_can_be_measured() {
    const SILENCE_DB: f64 = -300.0;
    let mut session = Session::quiet();
    AMPLITUDE.set(f32::NAN);
    let names = ["wideband_db", "wideband_peak_db"];
    assert_eq!(values(&session.first_line(), names), [None; 2]);
    AMPLITUDE.set(0.0);
    assert!(number(&session.next_summary(), "wideband_db") < SILENCE_DB);
}

#[test]
fn nothing_is_logged_when_not_playing() {
    let mut session = Session::quiet();
    session.state.running = false;
    let lines = health_lines(|| session.block());
    assert!(lines.is_empty(), "{lines:?}");
    assert_eq!(session.state.health.wideband.blocks, 0);
}

/// The main radio hears the channel of a sequential scan.
#[test]
fn a_line_during_a_sequential_scan_names_it_and_keeps_the_channel() {
    let mut session = Session::quiet();
    session.state.radio.set_squelch_enabled(true);
    let scanner = &mut session.state.scan.scanner;
    scanner.handle_event(sdr_scanner::ScannerEvent::SetEnabled(true));
    let line = session.first_line();
    assert_eq!(
        values(&line, ["scan", "mode"]),
        ["sequential", "manual"].map(Some)
    );
    assert!(line.field("measured_db").is_some());
}
