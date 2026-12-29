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
pub(crate) struct Mock {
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

fn live_adapter() -> AirspySource {
    let (receiver, stream) = pending();
    AirspySource {
        losses: Arc::clone(&stream.as_ref().expect("started").losses),
        test_receiver: Some(receiver),
        stream,
        sample_rates: vec![10_000_000.0, 2_500_000.0],
        ..AirspySource::new()
    }
}

#[test]
fn no_op_requires_a_live_driver_and_callback_even_with_buffered_samples() {
    for driver_exited in [true, false] {
        let mut source = live_adapter();
        if driver_exited {
            source.test_receiver.as_mut().expect("receiver").stopped = true;
        } else {
            source
                .stream
                .as_ref()
                .expect("stream")
                .dead
                .store(true, Ordering::Release);
        }
        assert!(matches!(
            source.tune(100_000_000.0),
            Err(SourceError::NotRunning)
        ));
        assert!(matches!(
            source.read_samples(&mut [Complex::default()], std::time::Duration::ZERO),
            Err(SourceError::NotRunning)
        ));
    }
}

#[test]
fn adapter_commits_only_successful_changes_and_discards_stale_iq_on_rollback() {
    for (kind, (old, new)) in TARGETS.into_iter().enumerate() {
        for fail in [false, true] {
            let mut source = live_adapter();
            source
                .test_receiver
                .as_mut()
                .expect("receiver")
                .fail_start
                .push_back(fail);
            let result = match kind {
                0 => source.tune(107_000_000.0),
                1 => source.set_converter_offset(120_000_000.0),
                _ => source.set_sample_rate(10_000_000.0),
            };
            assert_eq!(result.is_err(), fail);
            let expected = if fail { old } else { new };
            let hw = source
                .hardware_freq_hz(source.frequency)
                .expect("hardware tune");
            let rate = source.sample_rate();
            let receiver = source.test_receiver.as_mut().expect("receiver");
            assert_eq!(receiver.changes.last(), Some(&expected));
            match expected {
                Setting::Frequency(hz) => assert_eq!(hw, hz),
                Setting::RateIndex(index) => assert_eq!(rate, source.sample_rates[index as usize]),
            }
            let mut out = [Complex::default(); 8];
            assert_eq!(
                source
                    .read_samples(&mut out, std::time::Duration::ZERO)
                    .expect("no previous IQ")
                    .sample_count(),
                0
            );
            let receiver = source.test_receiver.as_mut().expect("receiver");
            settle(receiver, source.stream.as_mut().expect("running"), false);
            deliver(receiver, 8, -0.25);
            assert_eq!(
                source
                    .read_samples(&mut out, std::time::Duration::ZERO)
                    .expect("fresh")
                    .sample_count(),
                8
            );
            assert_eq!(out, [Complex::new(-0.5, -0.5); 8]);
        }
    }
}

#[test]
fn adapter_preserves_effective_rate_and_iq_on_equivalent_requests() {
    let mut source = live_adapter();
    source.tune(100_000_000.0).expect("same tune");
    source.set_converter_offset(0.0).expect("same offset");
    source
        .set_sample_rate(2_400_000.0)
        .expect("same rate index");
    assert_eq!(source.sample_rate(), 2_500_000.0);
    let mut out = vec![Complex::default(); 65_536];
    assert_eq!(
        source
            .read_samples(&mut out, std::time::Duration::ZERO)
            .expect("partial")
            .sample_count(),
        65_528
    );
    assert_eq!(out[0], Complex::new(0.5, 0.5));
    assert_eq!(
        source
            .read_samples(&mut out, std::time::Duration::ZERO)
            .expect("queued")
            .sample_count(),
        65_536
    );
    assert_eq!(out[0], Complex::new(1.0, 1.0));
    let receiver = source.test_receiver.expect("receiver");
    assert_eq!(receiver.callbacks.len(), 1);
    assert_eq!(receiver.changes, Vec::<Setting>::new());
}
