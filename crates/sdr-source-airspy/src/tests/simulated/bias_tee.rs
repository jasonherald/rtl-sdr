//! Antenna power on a receiver that is playing (#1107).
use super::*;

const PLAYING_HZ: f64 = 100_000_000.0;

/// Playing on a unit selected by its serial, which may keep a power setting.
fn playing_named(radio: &SimulatedRadio) -> Result<AirspySource, SourceError> {
    play(radio, named(radio), PLAYING_HZ)
}

#[test]
fn live_bias_toggle_pauses_and_settles() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing_named(&radio)?;
    source.set_bias_tee(true)?;
    assert_eq!(antenna_power(&radio), [true]);
    assert!(source.bias_tee, "kept for the next start of this unit");
    // The IQ that was unread at the change is dropped. So is every block
    // that the host could still hold from before it.
    radio.queue_blocks(POWERED_SETTLING_BLOCKS + 1);
    assert_eq!(
        pairs_until_the_stream_ends(&radio, &mut source),
        BLOCK_PAIRS
    );
    source.stop()?;
    assert_eq!(antenna_power(&radio), [true, false]);
    Ok(())
}

#[test]
fn live_bias_on_is_refused_after_the_unit_selection_changed() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing_named(&radio)?;
    // The selection applies to the next start. This session has the old unit.
    source.set_device_serial(Some(unit(radio.serial() + 1)));
    let error = source.set_bias_tee(true).expect_err("another unit");
    assert!(
        matches!(&error, SourceError::InvalidParameter(why) if why.contains("selection changed")),
        "{error}"
    );
    assert_eq!(antenna_power(&radio), []);
    assert!(!source.bias_tee);
    assert_same_stream(&mut source)?;
    // Switching power off is never refused.
    source.set_bias_tee(false)?;
    assert_eq!(antenna_power(&radio), [false]);
    source.stop()
}

#[test]
fn first_available_session_takes_a_live_toggle_for_this_session_only() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio, PLAYING_HZ)?;
    source.set_bias_tee(true)?;
    assert_eq!(antenna_power(&radio), [true]);
    // The next start can open another receiver.
    assert!(!source.bias_tee);
    source.stop()?;
    assert_eq!(antenna_power(&radio), [true, false]);
    Ok(())
}

/// A request that fails leaves the preference off, also when it was on.
/// The failed request switched the antenna power off, and the next start
/// must not switch it on unasked.
#[test]
fn a_failed_live_bias_request_forgets_a_preference_that_was_on() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing_named(&radio)?;
    source.set_bias_tee(true)?;
    assert!(source.bias_tee);
    radio.fail_next(Command::GpioWrite, TransferError::Stall);
    source.set_bias_tee(true).expect_err("stalled");
    assert!(!source.bias_tee);
    source.stop()
}

#[test]
fn failed_live_bias_on_switches_power_off_and_keeps_playing() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing_named(&radio)?;
    radio.fail_next(Command::GpioWrite, TransferError::Stall);
    let error = source.set_bias_tee(true).expect_err("stalled");
    assert!(
        matches!(&error, SourceError::AntennaPower { state: PowerState::Off, cause } if cause.contains("bias-T switched off")),
        "{error}"
    );
    // A failed transfer can still have changed the GPIO.
    assert_eq!(antenna_power(&radio), [true, false]);
    assert!(!source.bias_tee);
    radio.queue_blocks(POWERED_SETTLING_BLOCKS + 1);
    assert_eq!(
        pairs_until_the_stream_ends(&radio, &mut source),
        BLOCK_PAIRS
    );
    source.stop()
}
