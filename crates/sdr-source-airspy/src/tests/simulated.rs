//! The driver supplies a claimed handle so even a failed start cannot
//! enumerate or fall back to a physical receiver.
use super::*;
use libairspy_rs::{TransferError, commands::Command, test_util::SimulatedRadio};
use std::time::Duration;

mod range;

fn tunes(radio: &SimulatedRadio) -> Vec<u32> {
    radio
        .requests()
        .into_iter()
        .filter(|r| r.command == Command::SetFreq)
        .map(|r| u32::from_le_bytes(r.data.try_into().expect("frequency Hz")))
        .collect()
}

fn receive(radio: &SimulatedRadio, source: &mut AirspySource) -> Result<(), SourceError> {
    let mut buf = [Complex::default(); 128];
    // No residual IQ from the previous run. Feed enough R2 blocks to
    // cover the board buffer and the 10 ms settling interval.
    assert_eq!(
        source.read_samples(&mut buf, Duration::ZERO)?,
        ReadOutcome::Idle
    );
    radio.queue_blocks(3);
    let outcome = source.read_samples(&mut buf, Duration::from_secs(3))?;
    assert_eq!(outcome.sample_count(), buf.len());
    Ok(())
}

#[test]
fn simulated_r2_retunes_once_per_change_and_restarts_after_rejection() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = AirspySource {
        simulated: Some(radio.clone()),
        ..AirspySource::new()
    };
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
    let mut source = AirspySource {
        simulated: Some(radio.clone()),
        ..AirspySource::new()
    };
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
    let mut source = AirspySource {
        simulated: Some(radio.clone()),
        ..AirspySource::new()
    };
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
