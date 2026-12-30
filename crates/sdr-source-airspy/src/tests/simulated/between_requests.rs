//! Failures between two requests of one adapter call. The test thread
//! cannot script the radio there, so the driver's device is wrapped: it
//! forwards every request, and runs one step of the test before a setting
//! is written or before bias-T is switched on.
use super::*;
use crate::bias::{BiasDevice, Session};
use crate::diagnostics::End;
use crate::rx::{Receiver, Request, Stream};
use libairspy_rs::{Device, Error, conversion::Samples};

const RATE: u32 = 2_500_000;
const PREVIOUS_HZ: u32 = 100_000_000;
const REQUESTED_HZ: u32 = 107_000_000;

/// A request for a frequency without a converter: the one on display is
/// the tuner's.
fn tuned_to(tuner_hz: u32) -> Request {
    Request::Frequency {
        tuner_hz,
        display_hz: f64::from(tuner_hz),
    }
}

struct Stepped<'a> {
    device: Device,
    radio: &'a SimulatedRadio,
    /// Runs once, before the next setting is written.
    before_write: Option<fn(&SimulatedRadio)>,
    /// Runs before each request to switch bias-T on.
    before_bias_on: Option<fn(&SimulatedRadio, &Device)>,
}

impl<'a> Stepped<'a> {
    fn open(radio: &'a SimulatedRadio) -> Self {
        Self {
            device: radio.open(),
            radio,
            before_write: None,
            before_bias_on: None,
        }
    }

    fn step_before_write(&mut self) {
        if let Some(step) = self.before_write.take() {
            step(self.radio);
        }
    }
}

impl BiasDevice for Stepped<'_> {
    fn end(&self) -> End {
        self.device.end()
    }
    fn streaming(&self) -> bool {
        self.device.streaming()
    }
    fn bias(&self, enabled: bool) -> Result<(), Error> {
        if let (true, Some(step)) = (enabled, self.before_bias_on) {
            step(self.radio, &self.device);
        }
        self.device.bias(enabled)
    }
    fn stop(&mut self) -> Result<(), Error> {
        self.device.stop()
    }
}

impl Receiver for Stepped<'_> {
    fn run(
        &mut self,
        callback: impl FnMut(&Samples<'_>, u64) -> bool + Send + 'static,
    ) -> Result<(), Error> {
        self.device.run(callback)
    }
    fn set_frequency(&mut self, hz: u32) -> Result<(), Error> {
        self.step_before_write();
        self.device.set_frequency(hz)
    }
    fn select_rate(&mut self, index: u32) -> Result<u32, Error> {
        self.step_before_write();
        self.device.select_rate(index)
    }
}

/// The receiver-mode requests of a restart that cannot switch RX on: the
/// request for RX, the driver's own request for OFF after that failure,
/// and the request for OFF of the join that follows.
const RESTART_AND_JOIN_MODE_REQUESTS: usize = 3;

/// A failed change puts the previous setting back. First it joins the
/// failed run, which confirms that the receiver is off. If that fails, the
/// receiver may still be running, and the previous setting is not written
/// to it.
#[test]
fn rollback_does_not_write_the_previous_setting_to_a_receiver_that_did_not_stop()
-> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut device = Stepped::open(&radio);
    let mut slot = Some(Stream::start(&mut device, RATE)?);
    radio.take_requests();
    // The old run stops as it should. From then on the receiver answers
    // no request to change its mode.
    device.before_write = Some(|radio| {
        for _ in 0..RESTART_AND_JOIN_MODE_REQUESTS {
            radio.fail_next(Command::ReceiverMode, TransferError::Fault);
        }
    });
    let error = Stream::change(
        &mut slot,
        &mut device,
        tuned_to(PREVIOUS_HZ),
        tuned_to(REQUESTED_HZ),
    )
    .expect_err("RX did not start");
    assert!(
        matches!(&error, SourceError::TuneRestoreFailed { tune, restore }
            if tune.contains("Could not start reception") && restore.contains("OFF unconfirmed")),
        "{error}"
    );
    assert_eq!(
        tunes(&radio),
        [REQUESTED_HZ],
        "the previous one is not written"
    );
    assert!(slot.is_none());
    Ok(())
}

/// Antenna power can take the receiver down. A stream that ends while
/// bias-T is switched on fails the start with the driver's cause, and the
/// cleanup switches the power off again.
#[test]
fn stream_that_ends_at_bias_on_fails_the_start_with_the_drivers_cause() {
    let radio = SimulatedRadio::r2();
    let mut device = Stepped::open(&radio);
    device.before_bias_on = Some(|radio, device| {
        radio.fail_stream(TransferError::Disconnected);
        let deadline = Instant::now() + WAIT;
        while device.is_streaming() {
            assert!(Instant::now() < deadline, "the stream did not end");
            std::thread::sleep(POLL);
        }
    });
    let error = Session::new(device, None)
        .start(true, |_| Ok(RATE), Stream::start)
        .err()
        .expect("the stream ended");
    assert!(
        matches!(&error, SourceError::OpenFailed(why) if why.contains("disconnected")),
        "{error}"
    );
    assert_eq!(antenna_power(&radio), [false, true, false]);
}
