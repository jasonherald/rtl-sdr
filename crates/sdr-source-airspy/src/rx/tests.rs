use super::*;
use crate::diagnostics::End;
use crate::{AirspySource, bias::Session};
use libairspy_rs::{Error, RxStopReason, TransferError};
use sdr_pipeline::source_manager::Source;
use std::cell::RefCell;
use std::collections::VecDeque;

mod failures;
mod gate;
mod loss;
mod retune;
mod startup;
mod termination;
mod wait;

type Callback = Box<dyn FnMut(&Samples<'_>, u64) -> bool + Send>;

/// How one run of the driver ends. The mock derives its report and the
/// result of `stop` from this, as the driver does. So a test cannot pair a
/// panic with a clean stop, or a stream that is not running with no reason.
/// The driver's simulated radio produces every ending except a reader
/// panic, a late panic and a cancellation timeout
/// (`tests/simulated/outcomes.rs`).
#[derive(Clone, Copy)]
struct Ending {
    reason: RxStopReason,
    /// A worker panicked after another reason had been recorded.
    late_panic: bool,
    /// Receiver-OFF requests that fail, from the first of the teardown on.
    /// A run that ends by itself sends the first one itself.
    off_failures: usize,
    drain_timed_out: bool,
    /// The driver's loss total for the run, known once the workers join.
    dropped: Option<u64>,
}

impl Default for Ending {
    /// The owner's stop, with receiver OFF acknowledged.
    fn default() -> Self {
        Self::of(RxStopReason::Requested)
    }
}

impl Ending {
    const fn of(reason: RxStopReason) -> Self {
        Self {
            reason,
            late_panic: false,
            off_failures: 0,
            drain_timed_out: false,
            dropped: None,
        }
    }

    /// The driver knows of this panic as soon as the run has ended. It
    /// finds a late one at the join.
    fn ended_by_a_panic(self) -> bool {
        use RxStopReason::{ConsumerPanicked, ReaderPanicked};
        matches!(self.reason, ReaderPanicked | ConsumerPanicked)
    }

    fn panicked(self) -> bool {
        self.late_panic || self.ended_by_a_panic()
    }
}

/// Where the run of the mock is.
#[derive(Default, PartialEq)]
enum Phase {
    /// Not started, or stopped with its workers joined.
    #[default]
    Joined,
    Live,
    /// Ended by itself. The owner has not joined its workers yet.
    Ended,
}

/// The block that races the owner's stop.
#[derive(Default, Clone, Copy)]
enum Late {
    #[default]
    Float32,
    /// 16-bit samples, as from a driver at fault.
    Int16,
}

/// What a receiver-OFF request that failed returns.
fn off_refused() -> Error {
    TransferError::Fault.into()
}

/// Keep retired callbacks callable to inject completions even later
/// than the real `stop_rx` worker join would allow.
#[derive(Default)]
struct Mock {
    callbacks: Vec<Callback>,
    events: RefCell<Vec<&'static str>>,
    changes: Vec<Setting>,
    fail_write: VecDeque<bool>,
    fail_start: VecDeque<bool>,
    failed_on: bool,
    late: Late,
    /// How the run in progress ends: at the owner's stop, or before it when
    /// the test calls `end_run`. The stop that joins the run takes it, and
    /// leaves only the OFF failures that are still to come.
    ending: Ending,
    /// Every new run ends like this as soon as it has started.
    dies_at_start: Option<Ending>,
    /// For the one test of the adapter's defensive texts: the driver says
    /// that it is not streaming and records no reason. It cannot do that.
    unexplained_stop: bool,
    phase: Phase,
    off_confirmed: bool,
    off_error: Option<Error>,
    report: End,
}

impl Mock {
    /// The run ends by itself, as `ending` says: the driver records the
    /// reason, sends receiver OFF and stops streaming.
    fn end_run(&mut self) {
        assert_ne!(self.ending.reason, RxStopReason::Requested);
        self.phase = Phase::Ended;
        let _ = self.request_off();
        self.report = End {
            reason: Some(self.ending.reason),
            worker_panicked: self.ending.ended_by_a_panic(),
            off_error: self.off_error.clone(),
            ..End::default()
        };
    }

    fn request_off(&mut self) -> Result<(), Error> {
        if self.ending.off_failures == 0 {
            self.off_confirmed = true;
            return Ok(());
        }
        self.ending.off_failures -= 1;
        let error = off_refused();
        self.off_error.get_or_insert_with(|| error.clone());
        Err(error)
    }

    /// Record a change to the receiver, and fail it when the test asks.
    fn written(&mut self, setting: Setting) -> Result<(), Error> {
        self.changes.push(setting);
        if self.fail_write.pop_front().unwrap_or(false) {
            return Err(TransferError::Stall.into());
        }
        Ok(())
    }
}

impl BiasDevice for Mock {
    fn end(&self) -> End {
        self.report.clone()
    }
    fn bias(&self, enabled: bool) -> Result<(), Error> {
        self.events
            .borrow_mut()
            .push(if enabled { "ON" } else { "OFF" });
        if enabled && self.failed_on {
            return Err(Error::Busy);
        }
        Ok(())
    }
    fn streaming(&self) -> bool {
        self.phase == Phase::Live && !self.unexplained_stop
    }
    /// As `stop_rx`: a worker panic takes precedence over the result of the
    /// OFF request, and a later stop asks for OFF again.
    fn stop(&mut self) -> Result<(), Error> {
        self.events.borrow_mut().push("stop");
        if let Some(callback) = self.callbacks.last_mut() {
            match self.late {
                Late::Float32 => callback(&Samples::Float32(&[-1.0, -1.0]), 0),
                Late::Int16 => callback(&Samples::Int16(&[-1, -1]), 0),
            };
        }
        if self.phase == Phase::Live && self.ending.reason != RxStopReason::Requested {
            // The failure is found at the stop.
            self.end_run();
        }
        let joining = self.phase != Phase::Joined;
        let off = if self.off_confirmed {
            Ok(())
        } else {
            self.request_off()
        };
        if !joining {
            return off;
        }
        let ending = std::mem::take(&mut self.ending);
        // OFF failures that no request has met yet stay armed, as on the
        // radio. A stop after this one is a plain OFF request.
        self.ending.off_failures = ending.off_failures;
        self.phase = Phase::Joined;
        self.report = End {
            reason: Some(ending.reason),
            halt: None,
            worker_panicked: ending.panicked(),
            off_error: self.off_error.clone(),
            drain_timed_out: ending.drain_timed_out,
            dropped_samples: ending.dropped,
        };
        if ending.panicked() {
            return Err(Error::StreamingThread);
        }
        off
    }
}

impl Receiver for Mock {
    fn run(
        &mut self,
        mut callback: impl FnMut(&Samples<'_>, u64) -> bool + Send + 'static,
    ) -> Result<(), Error> {
        self.events.borrow_mut().push("start");
        if self.fail_start.pop_front().unwrap_or(false) {
            return Err(TransferError::Stall.into());
        }
        self.report = End::default();
        self.phase = Phase::Live;
        self.off_confirmed = false;
        self.off_error = None;
        // A callback before the driver returns cannot count as settled.
        callback(&Samples::Float32(&[0.0; 16]), 0);
        self.callbacks.push(Box::new(callback));
        if let Some(ending) = self.dies_at_start {
            self.ending = ending;
            self.end_run();
        }
        Ok(())
    }
    fn set_frequency(&mut self, hz: u32) -> Result<(), Error> {
        self.written(Setting::Frequency(hz))
    }
    fn select_rate(&mut self, index: u32) -> Result<u32, Error> {
        self.written(Setting::RateIndex(index))?;
        Ok(rate_of(index))
    }
}

/// The mock's rate table, in the order in which the R2 lists its rates.
fn rate_of(index: u32) -> u32 {
    if index == 0 { 10_000_000 } else { 2_500_000 }
}

impl Request {
    /// A tune without a converter, for the tests of this crate: the
    /// frequency on display is the tuner's.
    pub(crate) fn direct(tuner_hz: u32) -> Self {
        Self::Frequency {
            tuner_hz,
            display_hz: f64::from(tuner_hz),
        }
    }
}

/// The request that sends `setting`, as a user without a converter makes
/// it.
fn asked(setting: Setting) -> Request {
    match setting {
        Setting::Frequency(tuner_hz) => Request::direct(tuner_hz),
        Setting::RateIndex(index) => Request::Rate {
            index,
            hz: f64::from(rate_of(index)),
        },
    }
}

fn deliver(device: &mut Mock, pairs: usize, value: f32) {
    let callback = device.callbacks.last_mut().expect("started");
    assert!(callback(&Samples::Float32(&vec![value; pairs * 2]), 0));
}

fn read(stream: &mut Stream) -> Option<Complex> {
    let mut out = [Complex::default()];
    let n = stream.read(&mut out, Duration::ZERO).expect("read");
    (n > 0).then_some(out[0])
}

fn settle(device: &mut Mock, stream: &mut Stream, powered: bool) {
    let backlog = if powered { MAX_RX_BACKLOG_BLOCKS } else { 0 };
    for _ in 0..=backlog {
        deliver(device, 1, -1.0);
    }
    // Split exactly at the cutoff. The final partial settling block must
    // be discarded in full, including the first pair past the cutoff.
    deliver(device, stream.rate.div_ceil(100) as usize - 1, -1.0);
    deliver(device, 2, -1.0);
    assert_eq!(read(stream), None);
}

/// A run that has started. Its gate is still closed.
fn started() -> (Mock, Stream) {
    let mut device = Mock::default();
    let stream = Stream::start(&mut device, 2_500_000).expect("start");
    (device, stream)
}

/// A run that has settled, with nothing in its queue.
fn idle() -> (Mock, Stream) {
    let (mut receiver, mut stream) = started();
    stream.resume(false);
    settle(&mut receiver, &mut stream, false);
    (receiver, stream)
}

fn pending() -> (Mock, Option<Stream>) {
    let mut device = Mock::default();
    let mut stream = Stream::start(&mut device, 2_500_000).expect("start");
    stream.resume(false);
    settle(&mut device, &mut stream, false);
    deliver(&mut device, 65_536, 0.25);
    deliver(&mut device, 65_536, 0.5);
    let mut eight = [Complex::default(); 8];
    assert_eq!(stream.read(&mut eight, Duration::ZERO).expect("partial"), 8);
    (device, Some(stream))
}

const TARGETS: [(Setting, Setting); 3] = [
    (
        Setting::Frequency(100_000_000),
        Setting::Frequency(107_000_000),
    ),
    (
        Setting::Frequency(100_000_000),
        Setting::Frequency(220_000_000),
    ),
    (Setting::RateIndex(1), Setting::RateIndex(0)),
];

/// The stream state that the adapter keeps, with the mock in place of the
/// driver's handle. A source can hold only a `Device`, so these tests make
/// the adapter's calls on the stream and on the session themselves.
fn live_adapter() -> (Mock, AirspySource) {
    let (receiver, stream) = pending();
    let source = AirspySource {
        losses: Arc::clone(&stream.as_ref().expect("started").losses),
        stream,
        ..AirspySource::new()
    };
    (receiver, source)
}

/// What `AirspySource::read_samples` does with its session, without a wait.
fn read_now(
    source: &mut AirspySource,
    receiver: &Mock,
    output: &mut [Complex],
) -> Result<usize, SourceError> {
    let stream = source.stream.as_mut().ok_or(SourceError::NotRunning)?;
    stream.read_run(receiver, output, Duration::ZERO)
}

/// What `AirspySource::stop` does with its session.
fn stop(source: &mut AirspySource, receiver: Mock) -> Result<(), SourceError> {
    source.finish_session(Some(Session::new(receiver, None)))
}

/// A queued command can find the stream ended before a read does.
#[test]
fn no_op_requires_a_live_driver_and_callback_even_with_buffered_samples() {
    let (unchanged, _) = TARGETS[0];

    let (mut device, mut slot) = pending();
    device.ending = Ending::of(RxStopReason::Transfer(TransferError::Stall));
    device.end_run();
    let error = Stream::change(&mut slot, &mut device, asked(unchanged), asked(unchanged))
        .expect_err("ended");
    assert!(
        matches!(&error, SourceError::TuneRestoreFailed { tune, .. } if tune.contains("stalled")),
        "{error}"
    );
    assert!(slot.is_none());

    // The callback has refused a block for its format, and the driver has
    // not recorded that yet. The tune says why all the same.
    let (mut device, mut slot) = pending();
    assert!(!device.callbacks[0](&Samples::Int16(&[1, 2]), 0));
    let error = Stream::change(&mut slot, &mut device, asked(unchanged), asked(unchanged))
        .expect_err("ended");
    assert!(
        matches!(&error, SourceError::TuneRestoreFailed { tune, .. }
            if tune == "tune failed: Airspy RX ended. unexpected sample format"),
        "{error}"
    );
    assert!(slot.is_none());
}
