//! What the adapter reports when the receiver is unplugged: one error for
//! every request and for the stream, so that the controller can tell a
//! lost connection from a failed request (#1057).
use super::*;

const PLAYING_HZ: f64 = 100_000_000.0;
const OTHER_HZ: f64 = 107_000_000.0;
/// Index 0 of the R2's rate table. The receiver starts at index 1.
const OTHER_RATE_HZ: f64 = 10_000_000.0;
/// Linearity step 0.
const OTHER_STEP_TENTHS: i32 = 0;
/// More requests of one command than any call of the adapter sends.
const EVERY_REQUEST: usize = 16;
const ENDED: &str = "Airspy RX ended. USB device disconnected. Reconnect the Airspy";
const GONE: &str = "The Airspy was unplugged";

/// From now on the receiver answers nothing. The stream may still run: the
/// host can learn of the unplug from a request first.
fn unplug(radio: &SimulatedRadio) {
    for command in [
        Command::GpioWrite,
        Command::ReceiverMode,
        Command::SetFreq,
        Command::SetSamplerate,
        Command::SetVgaGain,
        Command::SetMixerGain,
        Command::SetLnaGain,
        Command::SetMixerAgc,
        Command::SetLnaAgc,
    ] {
        for _ in 0..EVERY_REQUEST {
            radio.fail_next(command, TransferError::Disconnected);
        }
    }
}

/// Playing on a named unit with antenna power on.
fn powered(radio: &SimulatedRadio) -> Result<AirspySource, SourceError> {
    let mut source = play(radio, named(radio), PLAYING_HZ)?;
    source.set_bias_tee(true)?;
    Ok(source)
}

fn cause(result: Result<(), SourceError>) -> String {
    match result {
        Err(SourceError::Disconnected { cause }) => cause,
        other => format!("not a lost connection: {other:?}"),
    }
}

/// The release cannot confirm antenna power or receiver OFF, and neither is
/// what the user has to read.
#[test]
fn stop_of_an_unplugged_receiver_is_a_lost_connection() -> Result<(), SourceError> {
    // The stop is the first to find out.
    let radio = SimulatedRadio::r2();
    let mut source = powered(&radio)?;
    unplug(&radio);
    assert_eq!(cause(source.stop()), GONE);

    // Antenna power is off, so only receiver OFF is asked for.
    let radio = SimulatedRadio::r2();
    let mut source = play(&radio, named(&radio), PLAYING_HZ)?;
    unplug(&radio);
    assert_eq!(cause(source.stop()), GONE);

    // The stream has ended, and no read has reported that.
    let radio = SimulatedRadio::r2();
    let mut source = powered(&radio)?;
    unplug(&radio);
    radio.fail_stream(TransferError::Disconnected);
    wait_for_the_end(&source);
    assert_eq!(cause(source.stop()), ENDED);

    // A read has reported it. The stop still cannot release the receiver.
    let radio = SimulatedRadio::r2();
    let mut source = powered(&radio)?;
    unplug(&radio);
    radio.fail_stream(TransferError::Disconnected);
    wait_for_the_end(&source);
    let read = source.read_samples(&mut [Complex::default()], WAIT);
    assert_eq!(cause(read.map(drop)), ENDED);
    assert_eq!(cause(source.stop()), GONE);
    Ok(())
}

/// One change to a playing receiver.
type Change = fn(&mut AirspySource) -> Result<(), SourceError>;

const CHANGES: [(&str, Change); 7] = [
    ("bias-T on", |source| source.set_bias_tee(true)),
    ("bias-T off", |source| source.set_bias_tee(false)),
    ("tune", |source| source.tune(OTHER_HZ)),
    ("fresh tune", |source| source.tune_fresh(PLAYING_HZ)),
    ("converter", |source| source.set_converter_offset(OTHER_HZ)),
    ("rate", |source| source.set_sample_rate(OTHER_RATE_HZ)),
    ("gain", |source| source.set_gain(OTHER_STEP_TENTHS)),
];

/// The failed restore of the previous setting does not hide that the
/// receiver is gone.
#[test]
fn every_change_to_an_unplugged_receiver_is_a_lost_connection() -> Result<(), SourceError> {
    for (name, change) in CHANGES {
        let radio = SimulatedRadio::r2();
        let mut source = powered(&radio)?;
        unplug(&radio);
        let error = change(&mut source).expect_err(name);
        assert!(
            matches!(error, SourceError::Disconnected { .. }),
            "{name}: {error:?}"
        );
        assert_eq!(cause(source.stop()), GONE, "{name}");
    }
    Ok(())
}

/// The setting is refused in one way and the receiver is gone when the old
/// one is put back.
#[test]
fn unplug_during_the_restore_of_a_setting_is_a_lost_connection() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = powered(&radio)?;
    radio.fail_next(Command::SetFreq, TransferError::Stall);
    radio.fail_next(Command::SetFreq, TransferError::Disconnected);
    let error = source.tune(OTHER_HZ).expect_err("unplugged");
    assert!(
        matches!(error, SourceError::Disconnected { .. }),
        "{error:?}"
    );
    source.stop()
}

/// The change fails as an unplug does, and the receiver then takes the old
/// setting and plays on. So it is connected, and the change was refused.
#[test]
fn change_whose_restore_brings_the_stream_back_is_no_lost_connection() -> Result<(), SourceError> {
    let changes: [(Command, Change); 2] = [
        (Command::SetFreq, |source| source.tune(OTHER_HZ)),
        (Command::SetSamplerate, |source| {
            source.set_sample_rate(OTHER_RATE_HZ)
        }),
    ];
    for (command, change) in changes {
        let radio = SimulatedRadio::r2();
        let mut source = powered(&radio)?;
        let rate = source.sample_rate();
        radio.fail_next(command, TransferError::Disconnected);
        let error = change(&mut source).expect_err("refused");
        assert!(
            matches!(
                error,
                SourceError::TuneFailed(_) | SourceError::InvalidParameter(_)
            ),
            "{command:?}: {error:?}"
        );
        assert!(error.to_string().contains(GONE), "{error}");
        assert!(source.stream.is_some(), "{command:?}");
        assert_eq!(source.sample_rate().to_bits(), rate.to_bits());
        receive(&radio, &mut source)?;
        source.stop()?;
    }
    Ok(())
}

/// A tune to the frequency in force sends nothing. It reports the end of
/// the stream that it finds.
#[test]
fn equivalent_tune_after_an_unplug_is_a_lost_connection() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = powered(&radio)?;
    radio.fail_stream(TransferError::Disconnected);
    wait_for_the_end(&source);
    assert_eq!(cause(source.tune(PLAYING_HZ)), ENDED);
    assert!(source.stream.is_none());
    source.stop()
}

/// The cleanup of the start fails too, and that is no second failure.
#[test]
fn unplug_during_a_start_is_a_lost_connection() {
    for command in [
        Command::SetFreq,
        Command::SetVgaGain,
        Command::GpioWrite,
        Command::ReceiverMode,
    ] {
        let radio = SimulatedRadio::r2();
        let mut source = named(&radio);
        source.set_bias_tee(true).expect("stored");
        for _ in 0..EVERY_REQUEST {
            radio.fail_next(command, TransferError::Disconnected);
        }
        let error = source.start().expect_err("unplugged");
        assert!(
            matches!(error, SourceError::Disconnected { .. }),
            "{command:?}: {error:?}"
        );
        assert!(source.device.is_none() && source.stream.is_none());
    }
}

/// A failed ON whose recovery OFF was acknowledged is a failed request, and
/// says that power is off, whatever the first error was.
#[test]
fn acknowledged_recovery_off_is_not_a_lost_connection() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = play(&radio, named(&radio), PLAYING_HZ)?;
    radio.fail_next(Command::GpioWrite, TransferError::Disconnected);
    let error = source.set_bias_tee(true).expect_err("refused");
    assert!(
        matches!(
            error,
            SourceError::AntennaPower {
                state: PowerState::Off,
                ..
            }
        ),
        "{error:?}"
    );
    source.stop()
}
