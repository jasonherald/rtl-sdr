use super::*;
use crate::bias::Session;
use std::cell::RefCell;
use std::collections::VecDeque;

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
}

impl BiasDevice for Mock {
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
    let n = stream.read(&mut out).expect("read");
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

#[test]
fn startup_discards_early_and_delayed_blocks_at_the_applied_rate() {
    for enabled in [false, true] {
        for hz in [2_500_000, 3_000_000, 10_000_000] {
            let session = Session::new(Mock::default(), Some(42));
            let (mut session, mut stream) = session
                .start(enabled, |_| Ok(hz), Stream::start)
                .expect("startup");
            let events = session.device.events.borrow().clone();
            if enabled {
                assert_eq!(events, ["OFF", "start", "ON"]);
            } else {
                assert_eq!(events, ["OFF", "start"]);
            }
            stream.resume(enabled);
            settle(&mut session.device, &mut stream, enabled);
            deliver(&mut session.device, 4, 0.25);
            assert_eq!(read(&mut stream), Some(Complex::new(0.5, 0.5)));
            session.shutdown().expect("shutdown");
        }
    }
}

#[test]
fn bias_failure_or_an_early_rx_exit_never_returns_a_stream() {
    for failed_on in [true, false] {
        let device = Mock {
            failed_on,
            stopped: !failed_on,
            ..Default::default()
        };
        let session = Session::new(device, Some(42));
        let err = session
            .start(true, |_| Ok(2_500_000), Stream::start)
            .err()
            .expect("setup failed");
        assert!(
            err.to_string()
                .contains(if failed_on { "GPIO" } else { "RX stopped" })
        );
    }
}

#[test]
fn stop_during_settling_does_not_wait_for_a_sample() {
    let (session, stream) = Session::new(Mock::default(), Some(42))
        .start(true, |_| Ok(10_000_000), Stream::start)
        .expect("start");
    stream.resume(true);
    session.shutdown().expect("stop");
    assert!(matches!(
        stream.blocks.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

fn pending() -> (Mock, Option<Stream>) {
    let mut device = Mock::default();
    let mut stream = Stream::start(&mut device, 2_500_000).expect("start");
    stream.resume(false);
    settle(&mut device, &mut stream, false);
    deliver(&mut device, 65_536, 0.25);
    deliver(&mut device, 65_536, 0.5);
    let mut eight = [Complex::default(); 8];
    assert_eq!(stream.read(&mut eight).expect("partial"), 8);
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

#[test]
fn successful_changes_exclude_the_partial_block_queue_and_late_callbacks() {
    for (previous, target) in TARGETS {
        let (mut device, mut slot) = pending();
        let rate = Stream::change(&mut slot, &mut device, previous, target).expect("change");
        assert_eq!(
            rate,
            if target == Setting::RateIndex(0) {
                10_000_000
            } else {
                2_500_000
            }
        );
        assert_eq!(device.changes, [target]);
        let mut stream = slot.expect("restarted");
        assert!(!device.callbacks[0](&Samples::Float32(&[-1.0; 2]), 0));
        assert_eq!(read(&mut stream), None);
        settle(&mut device, &mut stream, false);
        deliver(&mut device, 3, -0.125);
        assert_eq!(read(&mut stream), Some(Complex::new(-0.25, -0.25)));
    }
}

#[test]
fn same_hardware_target_preserves_the_partial_block_and_queue() {
    for (previous, _) in TARGETS {
        let (mut device, mut slot) = pending();
        Stream::change(&mut slot, &mut device, previous, previous).expect("unchanged");
        let mut stream = slot.expect("stream kept");
        assert_eq!(
            stream
                .read(&mut vec![Complex::default(); 65_536])
                .expect("remainder"),
            65_528
        );
        assert_eq!(read(&mut stream), Some(Complex::new(1.0, 1.0)));
        assert_eq!(device.changes, Vec::<Setting>::new());
        assert_eq!(device.callbacks.len(), 1);
    }
}

#[test]
fn failed_control_or_restart_reapplies_the_previous_setting_with_fresh_iq() {
    for (previous, target) in TARGETS {
        for write in [true, false] {
            let (mut device, mut slot) = pending();
            device.fail_write.push_back(write);
            device.fail_start.push_back(!write);
            let err = Stream::change(&mut slot, &mut device, previous, target)
                .expect_err("failed change");
            assert!(!matches!(err, SourceError::TuneRestoreFailed { .. }));
            assert_eq!(device.changes, [target, previous]);
            let mut stream = slot.expect("recovered");
            assert_eq!(stream.rate, 2_500_000);
            settle(&mut device, &mut stream, false);
            deliver(&mut device, 1, -0.25);
            assert_eq!(read(&mut stream), Some(Complex::new(-0.5, -0.5)));
        }
    }
}

#[test]
fn failed_stop_or_failed_restoration_cannot_deliver_more_samples() {
    for (previous, target) in TARGETS {
        for failed_stop in [true, false] {
            let (mut device, mut slot) = pending();
            device.failed_stop = failed_stop;
            device.fail_write.extend([true, true]);
            assert!(matches!(
                Stream::change(&mut slot, &mut device, previous, target),
                Err(SourceError::TuneRestoreFailed { .. })
            ));
            assert!(slot.is_none());
        }
    }
}

#[test]
fn live_bias_edit_drops_partial_queued_and_in_flight_samples() {
    let (mut device, slot) = pending();
    let mut stream = slot.expect("live");
    stream.pause();
    deliver(&mut device, 1, -1.0);
    stream.resume(true);
    settle(&mut device, &mut stream, true);
    deliver(&mut device, 1, 0.25);
    assert_eq!(read(&mut stream), Some(Complex::new(0.5, 0.5)));
}
