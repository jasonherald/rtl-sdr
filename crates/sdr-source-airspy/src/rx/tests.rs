use super::*;
use crate::{AirspySource, bias::Session};
use sdr_pipeline::source_manager::Source;
use std::cell::RefCell;
use std::collections::VecDeque;

mod loss;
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
fn fresh_tune_at_the_same_center_retires_the_partial_block_and_callbacks() {
    let (mut device, mut slot) = pending();
    let previous = Setting::Frequency(100_000_000);
    Stream::change_fresh(&mut slot, &mut device, previous, previous).expect("new generation");
    let mut stream = slot.expect("restarted");
    assert_eq!(device.changes, [previous]);
    assert!(!device.callbacks[0](&Samples::Float32(&[-1.0; 2]), 0));
    assert_eq!(read(&mut stream), None);
    settle(&mut device, &mut stream, false);
    deliver(&mut device, 3, -0.125);
    assert_eq!(read(&mut stream), Some(Complex::new(-0.25, -0.25)));
}

#[test]
fn same_hardware_target_preserves_the_partial_block_and_queue() {
    for (previous, _) in TARGETS {
        let (mut device, mut slot) = pending();
        Stream::change(&mut slot, &mut device, previous, previous).expect("unchanged");
        let mut stream = slot.expect("stream kept");
        assert_eq!(
            stream
                .read(&mut vec![Complex::default(); 65_536], Duration::ZERO)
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

#[test]
fn airspy_transfer_failure_survives_a_clean_join_and_restart_gets_a_fresh_report() {
    use libairspy_rs::{RxStopReason, TransferError};
    for (error, detail) in [
        (TransferError::Disconnected, "disconnected"),
        (TransferError::Stall, "stalled"),
    ] {
        let mut device = Mock::default();
        let mut stream = Stream::start(&mut device, 2_500_000).expect("open mock RX");
        device.report.reason = Some(RxStopReason::Transfer(error));
        device.callbacks.clear();
        let err = stream
            .read_run(&device, &mut [Complex::default()], Duration::ZERO)
            .expect_err("receive failure");
        assert!(err.to_string().contains(detail));
        assert!(stream.reported);
        let (reason, cleanup) = crate::diagnostics::join(&mut device, Some(&stream.losses));
        assert!(reason.expect("first stop cause").contains(detail));
        assert!(cleanup.is_ok());
        let mut fresh = Stream::start(&mut device, 2_500_000).expect("restart RX");
        assert!(device.end().reason.is_none());
        assert!(!fresh.reported);
        assert_eq!(
            fresh
                .read_run(&device, &mut [Complex::default()], Duration::ZERO)
                .expect("read after restart"),
            0
        );
        Session::new(device, None)
            .finish(true, None)
            .expect("clean stop");
    }
}

#[test]
fn airspy_join_surfaces_late_panic_cancellation_timeout_and_failed_off_once() {
    use libairspy_rs::{RxStopReason, TransferError};
    let report = crate::diagnostics::End {
        reason: Some(RxStopReason::Transfer(TransferError::Stall)),
        worker_panicked: true,
        off_error: Some("automatic OFF failed".into()),
        drain_timed_out: true,
        ..Default::default()
    };
    let device = Mock {
        after_join: Some(report),
        failed_stop: true,
        ..Mock::default()
    };
    let error = Session::new(device, None)
        .finish(true, None)
        .expect_err("unconfirmed stop")
        .to_string();
    for detail in [
        "stalled",
        "worker panicked",
        "cancellation timed out",
        "OFF unconfirmed",
        "automatic OFF failed",
    ] {
        assert_eq!(error.matches(detail).count(), 1, "{error}");
    }
}

#[test]
fn airspy_user_stop_preserves_unread_failure_and_successful_off_retry_is_quiet() {
    use libairspy_rs::RxStopReason;
    for reason in [
        RxStopReason::Requested,
        RxStopReason::ReaderPanicked,
        RxStopReason::ConsumerPanicked,
    ] {
        let device = Mock {
            after_join: Some(crate::diagnostics::End {
                reason: Some(reason),
                worker_panicked: reason != RxStopReason::Requested,
                off_error: Some("recovered".into()),
                ..Default::default()
            }),
            ..Mock::default()
        };
        let result = Session::new(device, None).finish(true, None);
        if reason == RxStopReason::Requested {
            result.expect("successful OFF retry");
        } else {
            assert!(
                matches!(result, Err(SourceError::RxTerminated(why)) if why.contains("panicked"))
            );
        }
    }
}

#[test]
fn airspy_queue_loss_spans_retunes_but_a_new_session_starts_clean() {
    use sdr_pipeline::source_manager::IqLoss;
    let mut device = Mock::default();
    let mut stream = Stream::start(&mut device, 2_500_000).expect("open");
    stream.resume(false);
    settle(&mut device, &mut stream, false);
    let send = device.callbacks.last_mut().expect("consumer");
    for _ in 0..BLOCK_CHANNEL_BOUND {
        assert!(send(&Samples::Float32(&[0.0; 4]), 0));
    }
    assert!(send(&Samples::Float32(&[0.0; 10]), 123));
    let totals = Arc::clone(&stream.losses);
    let mut slot = Some(stream);
    let (previous, next) = TARGETS[0];
    Stream::change(&mut slot, &mut device, previous, next).expect("retune");
    // Mock::stop also simulates one final callback racing the join.
    assert_eq!(
        totals.snapshot().total(),
        IqLoss {
            driver: 123,
            bridge: 6
        }
    );
    let mut next = slot.expect("new stream");
    settle(&mut device, &mut next, false);
    let send = device.callbacks.last_mut().expect("new consumer");
    assert!(send(&Samples::Float32(&[0.0; 2]), 7));
    assert_eq!(
        totals.snapshot().total(),
        IqLoss {
            driver: 130,
            bridge: 6
        }
    );
    device.stop().expect("stop");
    let fresh = Stream::start(&mut device, 2_500_000).expect("fresh");
    assert_eq!(fresh.losses.snapshot().total(), IqLoss::default());
}
