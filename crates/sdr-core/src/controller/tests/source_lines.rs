//! The log lines about the life of the source, from a test receiver through
//! the real controller. No test sleeps or claims a device.
use super::*;
use crate::messages::{AirspyUnit, GainEdit, GainEditId};
use sdr_types::log_capture::{LogLine, capture};
use sdr_types::{GainState, SourceError, diag};
use std::cell::Cell;
use std::sync::OnceLock;
use std::time::Instant;

mod life;
mod settings;

const DIAGNOSTIC: &str = "info,diag=debug";
/// The one rate of the receiver near a request, as an Airspy has.
const RATE_HZ: f64 = 2_500_000.0;
/// How long the receiver takes for each.
const OPEN: Duration = Duration::from_millis(40);
const CHANGE: Duration = Duration::from_millis(7);
const STOP: Duration = Duration::from_millis(30);

/// A request to the receiver.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Call {
    Start,
    Change,
    Read,
}

type Make = fn() -> SourceError;

thread_local! {
    static ELAPSED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static FAILS: Cell<Option<(Call, Make)>> = const { Cell::new(None) };
    static ENDED: Cell<bool> = const { Cell::new(false) };
    static CLOCK_READS: Cell<usize> = const { Cell::new(0) };
}

/// A clock that only the test and its receiver move.
pub(super) fn clock() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    CLOCK_READS.set(CLOCK_READS.get() + 1);
    *START.get_or_init(Instant::now) + ELAPSED.get()
}

pub(super) fn wait(time: Duration) {
    ELAPSED.set(ELAPSED.get() + time);
}

fn answer(call: Call) -> Result<(), SourceError> {
    match FAILS.get() {
        Some((fails, make)) if fails == call => Err(make()),
        _ => Ok(()),
    }
}

fn unplugged() -> SourceError {
    SourceError::Disconnected {
        cause: "no device".into(),
    }
}

fn stalled() -> SourceError {
    SourceError::ReadFailed("stalled".into())
}

/// A receiver that takes its time, and has one rate.
#[derive(Default)]
struct Receiver {
    open: bool,
}

impl Receiver {
    fn change(&self) -> Result<(), SourceError> {
        if !self.open {
            return Ok(());
        }
        wait(CHANGE);
        answer(Call::Change)
    }
}

impl Source for Receiver {
    fn name(&self) -> &'static str {
        "test receiver"
    }
    fn start(&mut self) -> Result<(), SourceError> {
        wait(OPEN);
        answer(Call::Start)?;
        self.open = true;
        Ok(())
    }
    fn stop(&mut self) -> Result<(), SourceError> {
        wait(STOP);
        Ok(())
    }
    fn tune(&mut self, _: f64) -> Result<(), SourceError> {
        self.change()
    }
    fn tune_now(&mut self, _: f64) -> Result<(), SourceError> {
        self.change()
    }
    fn sample_rate(&self) -> f64 {
        RATE_HZ
    }
    fn sample_rates(&self) -> &[f64] {
        &[RATE_HZ]
    }
    fn set_sample_rate(&mut self, _: f64) -> Result<(), SourceError> {
        self.change()
    }
    fn read_samples(&mut self, _: &mut [Complex], _: Duration) -> Result<ReadOutcome, SourceError> {
        answer(Call::Read)?;
        Ok(if ENDED.get() {
            ReadOutcome::EndOfStream
        } else {
            ReadOutcome::Idle
        })
    }
    fn gains(&self) -> &[i32] {
        &[0, 90, 200, 300, 400]
    }
    fn set_gain(&mut self, _: i32) -> Result<(), SourceError> {
        self.change()
    }
    fn set_gain_by_index(&mut self, _: u32) -> Result<(), SourceError> {
        self.change()
    }
    fn set_gain_mode(&mut self, _: bool) -> Result<(), SourceError> {
        self.change()
    }
    fn set_gain_profile(&mut self, _: bool, _: i32) -> Result<(), SourceError> {
        self.change()
    }
    fn set_rtl_agc(&mut self, _: bool) -> Result<(), SourceError> {
        self.change()
    }
    fn set_ppm_correction(&mut self, _: i32) -> Result<(), SourceError> {
        self.change()
    }
    fn set_offset_tuning(&mut self, _: bool) -> Result<(), SourceError> {
        self.change()
    }
    fn set_direct_sampling(&mut self, _: i32) -> Result<(), SourceError> {
        self.change()
    }
    fn set_converter_offset(&mut self, _: f64) -> Result<(), SourceError> {
        self.change()
    }
    fn set_bias_tee(&mut self, _: bool) -> Result<(), SourceError> {
        self.change()
    }
    fn rtl_serial(&self) -> Option<&str> {
        Some("unit-A")
    }
}

struct Session {
    state: DspState,
    tx: mpsc::Sender<DspToUi>,
    rx: mpsc::Receiver<DspToUi>,
}

impl Session {
    fn stopped(kind: SourceType) -> Self {
        FAILS.set(None);
        ENDED.set(false);
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.clock = clock;
        state.sink.offline = true;
        state.source_type = kind;
        state.airspy.unit = AirspyUnit::Serial(std::num::NonZeroU64::MIN);
        state.source_factory = Some(|_| Box::new(Receiver::default()));
        Self { state, tx, rx }
    }

    fn playing(kind: SourceType) -> Self {
        let mut session = Self::stopped(kind);
        session.command(UiToDsp::Start);
        assert!(session.state.running);
        session
    }

    fn command(&mut self, command: UiToDsp) {
        handle_command(&mut self.state, &self.tx, command);
    }

    fn block(&mut self) {
        let fft = SharedFftBuffer::new(self.state.frontend.fft_size());
        process_iq_block(&mut self.state, &self.tx, &fft);
    }

    /// The lines of `command` with this message.
    fn lines(&mut self, command: UiToDsp, message: &str) -> Vec<LogLine> {
        lines(message, || self.command(command))
    }
}

/// The lines that start with `message`, at the recommended filter.
pub(super) fn lines(message: &str, run: impl FnOnce()) -> Vec<LogLine> {
    let mut lines = capture(DIAGNOSTIC, run).1;
    lines.retain(|line| line.message.starts_with(message));
    lines
}

pub(super) fn only(mut lines: Vec<LogLine>) -> LogLine {
    assert_eq!(lines.len(), 1, "{lines:?}");
    lines.remove(0)
}

pub(super) fn assert_fields(line: &LogLine, expected: &[(&str, Option<&str>)]) {
    for (name, value) in expected {
        assert_eq!(line.field(name), *value, "{name} in {line:?}");
    }
}
