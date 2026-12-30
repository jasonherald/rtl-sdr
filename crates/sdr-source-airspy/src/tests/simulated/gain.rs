//! Gain edits on a receiver that is playing (#1107).
use super::*;

/// A step far from the default, so that its three stage gains differ.
const OTHER_STEP_TENTHS: i32 = 0;

const STAGES: [Command; 3] = [
    Command::SetVgaGain,
    Command::SetMixerGain,
    Command::SetLnaGain,
];

/// The gain of each stage, as the last request set it. The values belong
/// to the driver's preset table, so the tests compare them with each other.
fn stage_gains(radio: &SimulatedRadio) -> [Option<u16>; 3] {
    STAGES.map(|stage| settings(radio, stage).last().copied())
}

/// A receiver that is playing, and the stage gains that its start set.
fn started(radio: &SimulatedRadio) -> Result<(AirspySource, [Option<u16>; 3]), SourceError> {
    let mut source = closed(radio);
    source.start()?;
    let gains = stage_gains(radio);
    radio.take_requests();
    Ok((source, gains))
}

#[test]
fn live_gain_edit_reaches_the_receiver() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let (mut source, at_start) = started(&radio)?;
    source.set_gain(OTHER_STEP_TENTHS)?;
    let edited = stage_gains(&radio);
    assert!(edited.iter().all(Option::is_some), "{edited:?}");
    assert_ne!(edited, at_start);

    // Automatic gain keeps that baseline and switches both loops on.
    radio.take_requests();
    source.set_gain_mode(false)?;
    assert_eq!(stage_gains(&radio), edited);
    assert_eq!(settings(&radio, Command::SetLnaAgc), [0, 1]);
    assert_eq!(settings(&radio, Command::SetMixerAgc), [0, 1]);
    source.stop()
}

#[test]
fn live_gain_edit_restores_on_failure() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let (mut source, at_start) = started(&radio)?;
    let preference = source.gain.preference;
    // The last write of the preset fails, after the other stages changed.
    radio.fail_next(Command::SetLnaGain, TransferError::Stall);
    let error = source.set_gain(OTHER_STEP_TENTHS).expect_err("stalled");
    assert!(
        matches!(&error, SourceError::Gain { state: sdr_types::GainState::Restored, cause }
            if cause.contains("gain restored")),
        "{error}"
    );
    let attempted = STAGES.map(|stage| settings(&radio, stage).first().copied());
    assert_ne!(attempted, at_start);
    assert_eq!(stage_gains(&radio), at_start);
    assert_eq!(source.gain.preference, preference);
    assert_eq!(source.gain.confirmed, Some(preference));
    source.stop()
}

/// A request for what the receiver already has sends nothing: no stage is
/// written again, and no AGC loop is switched again.
#[test]
fn unchanged_live_gain_request_sends_nothing() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let (mut source, _) = started(&radio)?;
    source.set_gain(OTHER_STEP_TENTHS)?;
    radio.take_requests();
    source.set_gain(OTHER_STEP_TENTHS)?;
    assert_eq!(radio.requests(), [], "the same gain step");

    source.set_gain_mode(false)?;
    radio.take_requests();
    source.set_gain_mode(false)?;
    assert_eq!(radio.requests(), [], "the same gain mode");
    source.stop()
}
