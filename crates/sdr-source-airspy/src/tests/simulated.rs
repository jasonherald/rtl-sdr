//! The adapter on the driver's simulated radio. Every source here opens
//! it through the injected opener, so no test, not even one with a failed
//! start, can enumerate or claim a physical receiver.
use super::*;
use libairspy_rs::stream::MAX_RX_BACKLOG_BLOCKS;
use libairspy_rs::test_util::{SimulatedRadio, VendorRequest};
use libairspy_rs::{TransferError, commands::Command};
use sdr_types::PowerState;
use std::time::{Duration, Instant};

mod between_requests;
mod bias_tee;
mod changes;
mod ending;
mod format;
mod gain;
mod opener;
mod outcomes;
mod overrun;
mod range;
mod rates;
mod session;
mod texts;
mod unplugged;

/// IQ pairs in one block from the simulated radio, as in one USB transfer.
const BLOCK_PAIRS: usize = 65_536;
/// The bound on a wait for something that is on its way. The wait ends as
/// soon as that arrives, so this only limits how long a broken build hangs.
/// It is far above what a loaded CI runner needs to convert the blocks of a
/// bias-T settling in a debug build.
const WAIT: Duration = Duration::from_secs(30);
/// How often a test looks again at a state that no read waits on.
const POLL: Duration = Duration::from_millis(1);
/// Blocks that a new run at 2.5 MSPS drops while it settles: the board's
/// buffer, and one block for the 10 ms interval.
const SETTLING_BLOCKS: usize = 2;
/// A bias-T change can leave blocks from before it in the host as well.
const POWERED_SETTLING_BLOCKS: usize = SETTLING_BLOCKS + MAX_RX_BACKLOG_BLOCKS;

/// A closed source whose Play opens this radio, never the USB bus. The
/// radio is the first available unit and the one with its own serial.
fn closed(radio: &SimulatedRadio) -> AirspySource {
    let radio = radio.clone();
    AirspySource {
        opener: Box::new(move |selected| match selected {
            Some(serial) if serial.get() != radio.serial() => Err(SourceError::OpenFailed(
                format!("no Airspy {}", format_device_serial(serial.get())),
            )),
            _ => Ok(radio.open()),
        }),
        ..AirspySource::new()
    }
}

/// A closed source with this radio selected by its serial, as bias-T needs.
fn named(radio: &SimulatedRadio) -> AirspySource {
    let mut source = closed(radio);
    source.set_device_serial(Some(unit(radio.serial())));
    source
}

/// A receiver that is playing on `display_hz`, with unread IQ in its queue
/// and an empty request log.
fn playing(radio: &SimulatedRadio, display_hz: f64) -> Result<AirspySource, SourceError> {
    play(radio, closed(radio), display_hz)
}

fn play(
    radio: &SimulatedRadio,
    mut source: AirspySource,
    display_hz: f64,
) -> Result<AirspySource, SourceError> {
    source.tune(display_hz)?;
    source.start()?;
    receive(radio, &mut source)?;
    radio.take_requests();
    Ok(source)
}

/// A restart would have dropped the IQ that `playing` left unread.
fn assert_same_stream(source: &mut AirspySource) -> Result<(), SourceError> {
    let mut buf = [Complex::default(); 128];
    let outcome = source.read_samples(&mut buf, Duration::ZERO)?;
    assert_eq!(outcome.sample_count(), buf.len());
    Ok(())
}

/// Requests are compared one command at a time. The driver does not
/// promise the order of everything it sends.
fn requests_of(radio: &SimulatedRadio, command: Command) -> impl Iterator<Item = VendorRequest> {
    radio
        .requests()
        .into_iter()
        .filter(move |request| request.command == command)
}

fn tunes(radio: &SimulatedRadio) -> Vec<u32> {
    requests_of(radio, Command::SetFreq)
        .map(|r| u32::from_le_bytes(r.data.try_into().expect("frequency Hz")))
        .collect()
}

/// Antenna power as each bias-T request set it. The level of a GPIO write
/// travels in `wValue`.
fn antenna_power(radio: &SimulatedRadio) -> Vec<bool> {
    requests_of(radio, Command::GpioWrite)
        .map(|request| request.value != 0)
        .collect()
}

/// The argument of each request of a gain, AGC or rate setter, which
/// travels in `wIndex`.
fn settings(radio: &SimulatedRadio, command: Command) -> Vec<u16> {
    requests_of(radio, command)
        .map(|request| request.index)
        .collect()
}

/// The rate-table index of each sample-rate request.
fn rate_indices(radio: &SimulatedRadio) -> Vec<u32> {
    settings(radio, Command::SetSamplerate)
        .into_iter()
        .map(u32::from)
        .collect()
}

/// End the stream behind the blocks queued so far, and count the pairs that
/// reach the app before a read reports the end. The radio fails the transfer
/// only once the callback has returned for every block before it, so the
/// count does not depend on timing.
fn pairs_until_the_stream_ends(radio: &SimulatedRadio, source: &mut AirspySource) -> usize {
    radio.fail_stream(TransferError::Stall);
    pairs_before_the_end(source).0
}

/// Count the pairs that reach the app before a read reports the end of the
/// stream, and return that report with them.
fn pairs_before_the_end(source: &mut AirspySource) -> (usize, SourceError) {
    let mut buf = vec![Complex::default(); BLOCK_PAIRS];
    let deadline = Instant::now() + WAIT;
    let mut pairs = 0;
    loop {
        match source.read_samples(&mut buf, WAIT) {
            Ok(outcome) => pairs += outcome.sample_count(),
            Err(error) => {
                assert!(matches!(error, SourceError::ReadFailed(_)), "{error}");
                return (pairs, error);
            }
        }
        assert!(Instant::now() < deadline, "the stream did not end");
    }
}

fn receive(radio: &SimulatedRadio, source: &mut AirspySource) -> Result<(), SourceError> {
    receive_after(radio, source, SETTLING_BLOCKS)
}

/// Read from a run that has to drop `settling` blocks first.
fn receive_after(
    radio: &SimulatedRadio,
    source: &mut AirspySource,
    settling: usize,
) -> Result<(), SourceError> {
    let mut buf = [Complex::default(); 128];
    // No residual IQ from the previous run.
    assert_eq!(
        source.read_samples(&mut buf, Duration::ZERO)?,
        ReadOutcome::Idle
    );
    radio.queue_blocks(settling + 1);
    let outcome = source.read_samples(&mut buf, WAIT)?;
    assert_eq!(outcome.sample_count(), buf.len());
    Ok(())
}

/// Wait for the end of a stream that a queued failure ends. The radio fails
/// the transfer only once the callback has returned for every block before
/// it, so the queue and the loss counters are final afterwards.
fn wait_for_the_end(source: &AirspySource) {
    let session = source.device.as_ref().expect("open");
    let deadline = Instant::now() + WAIT;
    while session.device.is_streaming() {
        assert!(Instant::now() < deadline, "the stream did not end");
        std::thread::sleep(POLL);
    }
}

/// Wait until a stream that ended by itself has also sent its own
/// receiver-OFF request, failed or not. Whoever asks next then finds the
/// same state on every run. The request log must have been empty of such
/// requests when the stream ended, as `playing` leaves it.
fn wait_for_the_readers_off(radio: &SimulatedRadio, source: &AirspySource) {
    wait_for_the_end(source);
    let deadline = Instant::now() + WAIT;
    while requests_of(radio, Command::ReceiverMode).next().is_none() {
        assert!(Instant::now() < deadline, "the reader did not ask for OFF");
        std::thread::sleep(POLL);
    }
}

#[test]
fn simulated_r2_retunes_once_per_change_and_restarts_after_rejection() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = closed(&radio);
    source.set_converter_offset(120_000_000.0)?;
    source.tune(10_000_000.0)?;
    source.start()?;
    assert_eq!(source.sample_rate(), 2_500_000.0);
    assert!(matches!(source.start(), Err(SourceError::AlreadyRunning)));
    assert_eq!(tunes(&radio), [130_000_000]);
    receive(&radio, &mut source)?;
    source.tune_now(10_012_500.0)?;
    source.tune_now(10_012_500.0)?;
    receive(&radio, &mut source)?;
    radio.fail_next(Command::SetFreq, TransferError::Stall);
    assert!(matches!(
        source.tune_now(10_025_000.0),
        Err(SourceError::TuneFailed(_))
    ));
    assert_eq!(source.frequency, 10_012_500.0);
    assert_eq!(
        tunes(&radio),
        [130_000_000, 130_012_500, 130_025_000, 130_012_500]
    );
    receive(&radio, &mut source)?;
    source.stop()?;
    assert!(source.stream.is_none());
    Ok(())
}

#[test]
fn simulated_failed_initial_tune_leaves_no_session_and_allows_retry() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = closed(&radio);
    radio.fail_next(Command::SetFreq, TransferError::Stall);
    assert!(matches!(source.start(), Err(SourceError::TuneFailed(_))));
    assert!(source.device.is_none() && source.stream.is_none());
    assert!(source.gain.confirmed.is_none());
    source.start()?;
    receive(&radio, &mut source)?;
    source.stop()
}

#[test]
fn same_frequency_search_restarts_public_stream_and_flushes_old_iq() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = closed(&radio);
    assert_eq!(source.tuner_bands(), []);
    assert!(matches!(
        source.tune_fresh(147_000_000.0),
        Err(SourceError::NotRunning)
    ));
    assert_eq!(tunes(&radio), []);
    source.tune(146_000_000.0)?;
    source.start()?;
    assert!(
        source
            .tuner_bands()
            .iter()
            .any(|band| band.contains(&146_000_000))
    );
    receive(&radio, &mut source)?;
    source.tune_fresh(146_000_000.0)?;
    assert_eq!(tunes(&radio), [146_000_000, 146_000_000]);
    receive(&radio, &mut source)?;
    source.tune_fresh(146_500_000.0)?;
    receive(&radio, &mut source)?;
    radio.fail_next(Command::SetFreq, TransferError::Stall);
    assert!(matches!(
        source.tune_fresh(147_000_000.0),
        Err(SourceError::TuneFailed(_))
    ));
    assert_eq!(source.frequency, 146_500_000.0);
    assert_eq!(
        tunes(&radio),
        [
            146_000_000,
            146_000_000,
            146_500_000,
            147_000_000,
            146_500_000
        ]
    );
    receive(&radio, &mut source)?;
    source.stop()?;
    assert_eq!(source.tuner_bands(), []);
    Ok(())
}
