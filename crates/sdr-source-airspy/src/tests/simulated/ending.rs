//! How a read waits on a receiver that is playing, and how a stream that
//! ends by itself is reported.
use super::*;
use sdr_pipeline::read_contract::idle_read_waits;

const PLAYING_HZ: f64 = 100_000_000.0;
const OTHER_HZ: f64 = 107_000_000.0;
/// How long a read has waited when the test signals it.
const SIGNAL_AFTER: Duration = Duration::from_millis(30);

/// Signal a read that is waiting, and return what it returns. The read may
/// wait far longer than the answer may take, so a read that slept until its
/// timeout fails here, however slow the machine is. The tight bound on a
/// wake-up is asserted at the stream, in `rx/tests/wait.rs`.
fn during_wait(
    source: &mut AirspySource,
    signal: impl FnOnce() + Send,
) -> Result<ReadOutcome, SourceError> {
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(SIGNAL_AFTER);
            signal();
        });
        let start = Instant::now();
        let result = source.read_samples(&mut [Complex::default(); 8], WAIT);
        assert!(start.elapsed() < WAIT / 2, "the read slept through it");
        result
    })
}

/// A receiver that is playing, with nothing left to read.
fn idle(radio: &SimulatedRadio) -> Result<AirspySource, SourceError> {
    let mut source = playing(radio, PLAYING_HZ)?;
    let mut rest = vec![Complex::default(); BLOCK_PAIRS];
    while source.read_samples(&mut rest, Duration::ZERO)? != ReadOutcome::Idle {}
    Ok(source)
}

#[test]
fn idle_read_waits_on_a_receiver_that_is_playing() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = idle(&radio)?;
    idle_read_waits(&mut source);
    source.stop()
}

#[test]
fn block_arriving_during_a_wait_returns_promptly() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = idle(&radio)?;
    let outcome = during_wait(&mut source, || radio.queue_blocks(1))?;
    assert_ne!(outcome, ReadOutcome::Idle);
    source.stop()
}

/// Blocks that arrived before the stream ended are still in the queue when
/// it has ended. The reads hand all of them on, and only then report the
/// end.
#[test]
fn samples_queued_before_the_stream_ended_are_delivered_before_its_cause() -> Result<(), SourceError>
{
    const QUEUED_BLOCKS: usize = 3;
    let radio = SimulatedRadio::r2();
    let mut source = idle(&radio)?;
    radio.queue_blocks(QUEUED_BLOCKS);
    radio.fail_stream(TransferError::Stall);
    wait_for_the_end(&source);

    let (pairs, error) = pairs_before_the_end(&mut source);
    assert_eq!(pairs, QUEUED_BLOCKS * BLOCK_PAIRS);
    assert!(error.to_string().contains("stall"), "{error}");
    // The read has reported the failure, so the stop does not repeat it.
    source.stop()
}

#[test]
fn stream_ending_during_a_wait_ends_the_wait_with_its_cause() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = idle(&radio)?;
    let ended = during_wait(&mut source, || {
        radio.fail_stream(TransferError::Disconnected);
    });
    let error = ended.expect_err("ended");
    assert!(
        matches!(&error, SourceError::Disconnected { cause } if cause.contains("disconnected")),
        "{error}"
    );
    // The read has reported the failure, so the stop does not repeat it.
    source.stop()
}

#[test]
fn equivalent_tune_after_a_failed_stream_reports_the_cause_and_retires_the_stream()
-> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio, PLAYING_HZ)?;
    radio.fail_stream(TransferError::Stall);
    wait_for_the_end(&source);
    let error = source.tune(PLAYING_HZ).expect_err("ended");
    assert!(
        matches!(&error, SourceError::TuneRestoreFailed { tune, .. } if tune.contains("stalled")),
        "{error}"
    );
    assert_eq!(tunes(&radio), [], "nothing to tune");
    assert!(source.stream.is_none());
    assert!(matches!(
        source.read_samples(&mut [Complex::default()], Duration::ZERO),
        Err(SourceError::NotRunning)
    ));
    // The tune has reported the failure, so the stop does not repeat it.
    source.stop()
}

/// A tune to another frequency stops the old run first. It must not hide
/// that the run had already failed, with or without a clean stop.
#[test]
fn tune_after_a_failed_stream_reports_that_failure_and_does_not_retune() -> Result<(), SourceError>
{
    // The reader's own OFF request and the one of the tune both fail, or
    // neither does.
    for failed_off in [0, 2] {
        let radio = SimulatedRadio::r2();
        let mut source = playing(&radio, PLAYING_HZ)?;
        for _ in 0..failed_off {
            radio.fail_next(Command::ReceiverMode, TransferError::Fault);
        }
        radio.fail_stream(TransferError::Stall);
        wait_for_the_readers_off(&radio, &source);
        let error = source.tune(OTHER_HZ).expect_err("ended");
        let unconfirmed = usize::from(failed_off > 0);
        assert!(
            matches!(&error, SourceError::TuneRestoreFailed { restore, .. }
                if restore.matches("stalled").count() == 1
                    && restore.matches("OFF unconfirmed").count() == unconfirmed),
            "{failed_off} failed OFF: {error}"
        );
        assert_eq!(tunes(&radio), [], "nothing to tune");
        assert_eq!(source.frequency, PLAYING_HZ);
        assert!(source.stream.is_none());
        // The tune has reported the failure, and this stop confirms OFF.
        source.stop()?;
    }
    Ok(())
}
