//! What the log says when the power squelch opens and closes.
use super::*;
use crate::RadioModule;
use sdr_dsp::noise::NOISE_FLOOR_SETTLE_BLOCKS;
use sdr_types::diag::MAX_GATE_LINES_PER_WINDOW;
use sdr_types::log_capture::{LogLine, capture};
use sdr_types::{DemodMode, Stereo};
use std::cell::Cell;
use std::sync::OnceLock;
use std::time::Duration;

const DIAGNOSTIC: &str = "info,diag=debug";
const THRESHOLD_DB: f32 = -30.0;
/// 0 dB, and 40 dB below it.
const CALL: f32 = 1.0;
const NOISE: f32 = 0.01;
/// The level that auto-squelch first takes for the noise floor.
const FLOOR: f32 = 1e-6;
const BLOCK_LEN: usize = 100;
/// Room for the audio of a mode with a low IF rate.
const MOST_AUDIO_PER_IQ: usize = 32;

thread_local! {
    static SECONDS: Cell<u64> = const { Cell::new(0) };
}

/// A clock that only the test moves.
fn clock() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now) + Duration::from_secs(SECONDS.get())
}

fn manual() -> IfChain {
    let mut chain = IfChain::new().expect("a chain");
    chain.clock = clock;
    chain.set_squelch_enabled(true);
    chain.set_squelch_level(THRESHOLD_DB);
    chain
}

fn feed(chain: &mut IfChain, amplitudes: &[f32]) {
    let mut output = [Complex::default(); BLOCK_LEN];
    for amplitude in amplitudes {
        let block = [Complex::new(*amplitude, 0.0); BLOCK_LEN];
        chain.process(&block, &mut output).expect("one block");
    }
}

fn lines(chain: &mut IfChain, amplitudes: &[f32]) -> Vec<LogLine> {
    capture(DIAGNOSTIC, || feed(chain, amplitudes)).1
}

/// The values of `names` in `line`.
fn fields<'a, const N: usize>(line: &'a LogLine, names: [&str; N]) -> [Option<&'a str>; N] {
    assert_eq!(
        (&*line.target, &*line.message),
        (diag::GATE, "gate transition")
    );
    names.map(|name| line.field(name))
}

#[test]
fn a_manual_squelch_logs_each_open_and_close_with_level_and_threshold() {
    let lines = lines(&mut manual(), &[NOISE, CALL, CALL, NOISE, NOISE]);
    let [open, close] = <[LogLine; 2]>::try_from(lines).expect("two transitions");
    let names = ["gate", "transition", "mode", "measured_db", "threshold_db"];
    let values = |transition, level| ["power", transition, "manual", level, "-30.0"].map(Some);
    assert_eq!(fields(&open, names), values("open", "0.0"));
    assert_eq!(fields(&close, names), values("closed", "-40.0"));
    assert_eq!(close.field("noise_floor_db"), None);
}

#[test]
fn an_auto_squelch_logs_each_open_and_close_with_its_noise_floor() {
    let mut chain = manual();
    chain.set_auto_squelch_enabled(true);
    feed(&mut chain, &[FLOOR; NOISE_FLOOR_SETTLE_BLOCKS as usize + 1]);
    let lines = lines(&mut chain, &[CALL, FLOOR]);
    let [open, close] = <[LogLine; 2]>::try_from(lines).expect("two transitions");
    for (line, transition, margin_db) in [(&open, "open", 10.0), (&close, "closed", 6.0)] {
        assert_eq!(
            fields(line, ["transition", "mode"]),
            [transition, "auto"].map(Some)
        );
        let value = |name| -> f64 {
            let text = line.field(name).expect(name);
            text.parse().expect("a number")
        };
        // Each is rounded to a hundredth.
        let margin = value("threshold_db") - value("noise_floor_db");
        assert!((margin - margin_db).abs() < 0.02, "{line:?}");
        assert!(value("settle_count") > f64::from(NOISE_FLOOR_SETTLE_BLOCKS));
    }
}

#[test]
fn a_flapping_gate_is_limited_and_the_next_line_tells_what_was_left_out() {
    const LEFT_OUT: usize = 3;
    let max = MAX_GATE_LINES_PER_WINDOW as usize;
    let mut chain = manual();
    let flaps: Vec<f32> = [CALL, NOISE]
        .into_iter()
        .cycle()
        .take(max + LEFT_OUT)
        .collect();
    let first = lines(&mut chain, &flaps);
    assert_eq!(first.len(), max);
    assert!(
        first
            .iter()
            .all(|line| line.field("suppressed") == Some("0"))
    );
    SECONDS.set(1);
    let next = lines(&mut chain, &[CALL]);
    assert_eq!(next[0].field("suppressed"), Some("3"));
}

/// The last thing that the log says of a gate must be true.
#[test]
fn a_burst_ends_with_a_line_that_gives_the_gates_last_state() {
    let max = MAX_GATE_LINES_PER_WINDOW as usize;
    // The amplitudes alternate, so an odd count of flaps ends open.
    for (flaps, last, kept, state) in [
        (max + 2, CALL, NOISE, "still_open"),
        (max + 1, NOISE, CALL, "still_closed"),
    ] {
        SECONDS.set(0);
        let mut chain = manual();
        let burst: Vec<f32> = [CALL, NOISE].into_iter().cycle().take(flaps).collect();
        assert_eq!(burst.last().map(|a| a.to_bits()), Some(last.to_bits()));
        assert_eq!(lines(&mut chain, &burst).len(), max);
        assert!(lines(&mut chain, &[last; 3]).is_empty(), "the cap holds");
        SECONDS.set(1);
        let after = lines(&mut chain, &[last; 3]);
        let [line] = <[LogLine; 1]>::try_from(after).expect("one line, then silence");
        let suppressed = (flaps - max).to_string();
        assert_eq!(
            fields(&line, ["transition", "suppressed"]),
            [state, &suppressed].map(Some)
        );
        // It counts as one of the lines of its second.
        let more: Vec<f32> = [kept, last].into_iter().cycle().take(max + 1).collect();
        assert_eq!(lines(&mut chain, &more).len(), max - 1);
    }
}

/// The `transition` and `mode` of each line that `radio` writes for a block
/// of noise after `change`. The threshold is on every line.
fn after(
    radio: &mut RadioModule,
    change: impl FnOnce(&mut RadioModule),
) -> Vec<[Option<String>; 2]> {
    let block = [Complex::new(NOISE, 0.0); BLOCK_LEN];
    let mut out = vec![Stereo::default(); BLOCK_LEN * MOST_AUDIO_PER_IQ];
    let ((), lines) = capture(DIAGNOSTIC, || {
        change(radio);
        radio.process(&block, &mut out).expect("one block");
        radio.process(&block, &mut out).expect("an unchanged block");
    });
    let of_gate = lines.iter().filter(|line| line.target == diag::GATE);
    let values = of_gate.map(|line| {
        assert_eq!(
            fields(line, ["gate", "threshold_db"]),
            ["power", "-30.0"].map(Some)
        );
        fields(line, ["transition", "mode"]).map(|value| value.map(str::to_owned))
    });
    values.collect()
}

/// A closed gate that stops gating lets audio through with no edge.
#[test]
fn a_power_squelch_that_stops_or_starts_gating_is_logged_whatever_the_cause() {
    let mut radio = RadioModule::with_default_rate().expect("a radio");
    radio.set_mode(DemodMode::Nfm).expect("NFM");
    radio.set_squelch(THRESHOLD_DB);
    radio.set_squelch_enabled(true);
    radio.if_chain_mut().clock = clock;
    assert_eq!(after(&mut radio, |_| {}).len(), 0, "closed from the start");
    assert!(!radio.if_chain().squelch_open());

    let line = |transition: &str, mode: &str| [transition, mode].map(|text| Some(text.to_owned()));
    let off = [line("gating_off", "off")];
    let on = [line("gating_on", "manual")];
    let to_cw = after(&mut radio, |radio| {
        radio.set_mode(DemodMode::Cw).expect("CW");
    });
    assert_eq!(to_cw, off, "CW does not allow a squelch");
    let back = after(&mut radio, |radio| {
        radio.set_mode(DemodMode::Nfm).expect("NFM");
        radio.set_squelch_enabled(true);
    });
    assert_eq!(back, on);
    let switched_off = after(&mut radio, |radio| radio.set_squelch_enabled(false));
    assert_eq!(switched_off, off);
    let switched_on = after(&mut radio, |radio| radio.set_squelch_enabled(true));
    assert_eq!(switched_on, on);
    let changed_back = after(&mut radio, |radio| {
        radio.set_squelch_enabled(false);
        radio.set_squelch_enabled(true);
    });
    assert_eq!(changed_back.len(), 0, "no block passed without the gate");
}

/// The last edge is suppressed, and then the gate stops gating.
#[test]
fn a_gate_that_stops_gating_in_a_burst_ends_with_a_line_that_says_so() {
    let mut chain = manual();
    let burst: Vec<f32> = [CALL, NOISE]
        .into_iter()
        .cycle()
        .take(MAX_GATE_LINES_PER_WINDOW as usize + 1)
        .collect();
    feed(&mut chain, &[NOISE]);
    let of_burst = capture(DIAGNOSTIC, || feed(&mut chain, &burst)).1;
    assert_eq!(of_burst.len(), burst.len() - 1);
    chain.set_squelch_enabled(false);
    assert_eq!(lines(&mut chain, &[NOISE]), [], "the cap holds");
    SECONDS.set(1);
    let after = lines(&mut chain, &[NOISE; 2]);
    let [line] = <[LogLine; 1]>::try_from(after).expect("one line, then silence");
    assert_eq!(
        fields(&line, ["transition", "mode", "suppressed"]),
        ["gating_off", "off", "2"].map(Some)
    );
}

#[test]
fn a_quiet_gate_logs_nothing_and_reads_no_clock() {
    let mut chain = manual();
    chain.clock = || unreachable!("no edge, and none was suppressed");
    assert_eq!(lines(&mut chain, &[NOISE; 3]), []);
}

#[test]
fn nothing_is_computed_for_a_log_line_when_debug_is_off() {
    let mut chain = manual();
    chain.clock = || unreachable!("the time is read for a line only");
    feed(&mut chain, &[CALL, NOISE]);
    let ((), lines) = capture("info", || feed(&mut chain, &[CALL, NOISE]));
    assert!(lines.is_empty(), "{lines:?}");
}
