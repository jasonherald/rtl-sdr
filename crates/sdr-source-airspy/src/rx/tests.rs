use super::*;
use crate::{AirspySource, bias::Session};
use sdr_pipeline::source_manager::Source;
use std::cell::RefCell;
use std::collections::VecDeque;

mod failures;
mod loss;
mod retune;
mod startup;
mod termination;
mod wait;

type Callback = Box<dyn FnMut(&Samples<'_>, u64) -> bool + Send>;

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
    stopped: bool,
    failed_stop: bool,
    report: crate::diagnostics::End,
    after_join: Option<crate::diagnostics::End>,
}

impl BiasDevice for Mock {
    fn end(&self) -> crate::diagnostics::End {
        self.report.clone()
    }
    fn bias(&self, enabled: bool) -> Result<(), String> {
        self.events
            .borrow_mut()
            .push(if enabled { "ON" } else { "OFF" });
        if enabled && self.failed_on {
            return Err("GPIO".into());
        }
        Ok(())
    }
    fn streaming(&self) -> bool {
        !self.stopped
    }
    fn stop(&mut self) -> Result<(), String> {
        self.events.borrow_mut().push("stop");
        if let Some(callback) = self.callbacks.last_mut() {
            callback(&Samples::Float32(&[-1.0, -1.0]), 0);
        }
        if let Some(report) = self.after_join.take() {
            self.report = report;
        }
        if self.failed_stop {
            return Err("stop failed".into());
        }
        Ok(())
    }
}

impl Receiver for Mock {
    fn run(
        &mut self,
        mut callback: impl FnMut(&Samples<'_>, u64) -> bool + Send + 'static,
    ) -> Result<(), SourceError> {
        self.events.borrow_mut().push("start");
        if self.fail_start.pop_front().unwrap_or(false) {
            return Err(SourceError::NotRunning);
        }
        self.report = crate::diagnostics::End::default();
        // A callback before the driver returns cannot count as settled.
        callback(&Samples::Float32(&[0.0; 16]), 0);
        self.callbacks.push(Box::new(callback));
        Ok(())
    }
    fn apply(&mut self, setting: Setting, rate: u32) -> Result<u32, SourceError> {
        self.changes.push(setting);
        if self.fail_write.pop_front().unwrap_or(false) {
            return Err(SourceError::TuneFailed("stall".into()));
        }
        Ok(match setting {
            Setting::Frequency(_) => rate,
            Setting::RateIndex(0) => 10_000_000,
            Setting::RateIndex(_) => 2_500_000,
        })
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

#[test]
fn no_op_requires_a_live_driver_and_callback_even_with_buffered_samples() {
    for driver_exited in [true, false] {
        let (mut device, mut slot) = pending();
        if driver_exited {
            device.stopped = true;
        } else {
            slot.as_ref()
                .expect("stream")
                .dead
                .store(true, Ordering::Release);
        }
        let (unchanged, _) = TARGETS[0];
        assert!(matches!(
            Stream::change(&mut slot, &mut device, unchanged, unchanged),
            Err(SourceError::NotRunning)
        ));
        assert!(slot.is_none());
    }
}
