//! The whole text of each error that carries a driver error out of the
//! adapter through one of its device seams (#1095). The driver's error is
//! in these texts in plain words: its message without the C constant and
//! the code that the driver's `Display` starts with.
use super::*;
use crate::gain::{GainDevice, GainState, Profile};
use libairspy_rs::{Device, Error};

const PLAYING_HZ: u32 = 100_000_000;
const OTHER_HZ: u32 = 107_000_000;
/// Index 0 of the R2's rate table. The receiver starts at index 1.
const OTHER_RATE_HZ: f64 = 10_000_000.0;
/// Linearity step 0.
const OTHER_STEP_TENTHS: i32 = 0;
/// An upconverter's offset, and a shortwave frequency that it brings into
/// the receiver's range.
const CONVERTER_HZ: f64 = 120_000_000.0;
const SHORTWAVE_HZ: f64 = 14_200_000.0;

/// The driver's message for a request that the radio stalled, and for
/// one that it failed.
const STALL: &str = "endpoint stalled";
const FAULT: &str = "hardware fault or protocol violation";
/// The start of the report of a stop, after the receiver was unplugged
/// and its stream ended.
const UNPLUGGED: &str = "read failed: Airspy RX ended. USB device disconnected. Reconnect the \
                         Airspy. Airspy RX shutdown failed";

/// Fail the next `count` requests of one command with a stall.
fn stall(radio: &SimulatedRadio, command: Command, count: usize) {
    for _ in 0..count {
        radio.fail_next(command, TransferError::Stall);
    }
}

fn playing(radio: &SimulatedRadio) -> Result<AirspySource, SourceError> {
    super::playing(radio, f64::from(PLAYING_HZ))
}

fn text<T>(result: Result<T, SourceError>) -> String {
    match result {
        Ok(_) => "no error".to_owned(),
        Err(error) => error.to_string(),
    }
}

/// The driver's handle, with a stall armed just before one of the two AGC
/// loops is switched on. A preset switches both loops off first, so
/// `fail_next` alone cannot reach the request that switches one on.
struct StallsAtAgc<'a> {
    device: Device,
    radio: &'a SimulatedRadio,
    loop_command: Command,
}

impl StallsAtAgc<'_> {
    fn arm(&self, command: Command) {
        if self.loop_command == command {
            stall(self.radio, command, 1);
        }
    }
}

impl GainDevice for StallsAtAgc<'_> {
    fn linearity(&self, step: u8) -> Result<(), Error> {
        self.device.linearity(step)
    }
    fn enable_lna_agc(&self) -> Result<(), Error> {
        self.arm(Command::SetLnaAgc);
        self.device.enable_lna_agc()
    }
    fn enable_mixer_agc(&self) -> Result<(), Error> {
        self.arm(Command::SetMixerAgc);
        self.device.enable_mixer_agc()
    }
}

/// A change from manual to automatic gain whose request to switch one loop
/// on stalls. The previous preset is then restored.
fn agc_refused(loop_command: Command) -> String {
    let radio = SimulatedRadio::r2();
    let device = StallsAtAgc {
        device: radio.open(),
        radio: &radio,
        loop_command,
    };
    let manual = Profile::default();
    let mut gain = GainState {
        preference: manual,
        confirmed: Some(manual),
    };
    let automatic = Profile {
        manual: false,
        ..manual
    };
    text(gain.update(Some(&device), automatic))
}

#[test]
fn gain_errors_name_the_stage_and_say_why() -> Result<(), SourceError> {
    let step = Profile::default().step;

    // The last stage of the new preset stalls. The old preset is restored.
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio)?;
    stall(&radio, Command::SetLnaGain, 1);
    assert_eq!(
        text(source.set_gain(OTHER_STEP_TENTHS)),
        format!("invalid parameter: linearity step 0: {STALL}. Previous Airspy gain restored")
    );

    // The same stage stalls again while the old preset is restored.
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio)?;
    stall(&radio, Command::SetLnaGain, 2);
    assert_eq!(
        text(source.set_gain(OTHER_STEP_TENTHS)),
        format!(
            "Gain update failed (linearity step 0: {STALL}). Restoring the previous gain \
             also failed (linearity step {step}: {STALL})"
        )
    );

    assert_eq!(
        agc_refused(Command::SetLnaAgc),
        format!("invalid parameter: LNA AGC: {STALL}. Previous Airspy gain restored")
    );
    assert_eq!(
        agc_refused(Command::SetMixerAgc),
        format!("invalid parameter: mixer AGC: {STALL}. Previous Airspy gain restored")
    );

    // The preset of a start.
    let radio = SimulatedRadio::r2();
    stall(&radio, Command::SetVgaGain, 1);
    assert_eq!(
        text(closed(&radio).start()),
        format!("device open failed: Airspy gain setup failed: linearity step {step}: {STALL}")
    );
    Ok(())
}

#[test]
fn start_and_setting_errors_name_the_request_and_say_why() -> Result<(), SourceError> {
    // The request that starts reception.
    let radio = SimulatedRadio::r2();
    stall(&radio, Command::ReceiverMode, 1);
    assert_eq!(
        text(closed(&radio).start()),
        format!("device open failed: Could not start reception: {STALL}")
    );

    // A frequency that the playing receiver does not take. The previous
    // one is applied again.
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio)?;
    stall(&radio, Command::SetFreq, 1);
    assert_eq!(
        text(source.tune(f64::from(OTHER_HZ))),
        format!("tune failed: 107.000 MHz: {STALL}")
    );

    // Neither the new frequency nor the previous one is taken.
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio)?;
    stall(&radio, Command::SetFreq, 2);
    assert_eq!(
        text(source.tune(f64::from(OTHER_HZ))),
        format!(
            "tune failed: 107.000 MHz: {STALL}. Restoring the previous frequency also failed \
             (tune failed: 100.000 MHz: {STALL})"
        )
    );

    // A sample rate that the playing receiver does not take.
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio)?;
    stall(&radio, Command::SetSamplerate, 1);
    assert_eq!(
        text(source.set_sample_rate(OTHER_RATE_HZ)),
        format!("invalid parameter: Could not set the sample rate to 10.0 Msps: {STALL}")
    );
    Ok(())
}

/// Each of the two rates is named. The words around them are the shared
/// error's, which speaks of a frequency for every failed restore.
#[test]
fn rate_change_that_cannot_be_undone_names_both_rates() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio)?;
    stall(&radio, Command::SetSamplerate, 2);
    assert_eq!(
        text(source.set_sample_rate(OTHER_RATE_HZ)),
        format!(
            "invalid parameter: Could not set the sample rate to 10.0 Msps: {STALL}. Restoring \
             the previous frequency also failed (invalid parameter: Could not set the sample \
             rate to 2.5 Msps: {STALL})"
        )
    );
    Ok(())
}

/// A change of the converter offset moves the tuner and keeps the
/// frequency on display. When the playing receiver does not take it, the
/// text names the frequency on display, for the new tuner frequency and
/// for the previous one.
#[test]
fn refused_converter_change_names_the_frequency_on_display() -> Result<(), SourceError> {
    let refused = format!("tune failed: 100.000 MHz: {STALL}");

    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio)?;
    stall(&radio, Command::SetFreq, 1);
    assert_eq!(text(source.set_converter_offset(CONVERTER_HZ)), refused);
    // The receiver was asked for the sum, and then for the previous one.
    assert_eq!(tunes(&radio), [220_000_000, PLAYING_HZ]);

    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio)?;
    stall(&radio, Command::SetFreq, 2);
    assert_eq!(
        text(source.set_converter_offset(CONVERTER_HZ)),
        format!("{refused}. Restoring the previous frequency also failed ({refused})")
    );
    Ok(())
}

/// A receiver behind a converter, playing on a shortwave frequency.
fn playing_shortwave(radio: &SimulatedRadio) -> Result<AirspySource, SourceError> {
    /// Another shortwave frequency than the one that the tests tune to.
    const PLAYING_SHORTWAVE_HZ: f64 = 7_100_000.0;
    let mut source = closed(radio);
    source.set_converter_offset(CONVERTER_HZ)?;
    play(radio, source, PLAYING_SHORTWAVE_HZ)
}

/// With a converter, the frequency on display is not the one that the
/// receiver is asked for. A tune that the playing receiver does not take
/// names the one on display, in the words of a start that fails at the
/// same frequency.
#[test]
fn refused_tune_under_a_converter_names_the_frequency_on_display() -> Result<(), SourceError> {
    let refused = format!("tune failed: 14.200 MHz: {STALL}");

    let radio = SimulatedRadio::r2();
    let mut source = playing_shortwave(&radio)?;
    stall(&radio, Command::SetFreq, 1);
    assert_eq!(text(source.tune(SHORTWAVE_HZ)), refused);
    // The receiver was asked for the sum, and then for the previous one.
    assert_eq!(tunes(&radio), [134_200_000, 127_100_000]);

    // The tune that starts a new run at any frequency.
    let radio = SimulatedRadio::r2();
    let mut source = playing_shortwave(&radio)?;
    stall(&radio, Command::SetFreq, 1);
    assert_eq!(text(source.tune_fresh(SHORTWAVE_HZ)), refused);

    // The previous frequency is not taken either. It reads as on display
    // too.
    let radio = SimulatedRadio::r2();
    let mut source = playing_shortwave(&radio)?;
    stall(&radio, Command::SetFreq, 2);
    assert_eq!(
        text(source.tune(SHORTWAVE_HZ)),
        format!(
            "{refused}. Restoring the previous frequency also failed (tune failed: 7.100 MHz: \
             {STALL})"
        )
    );

    // A start that fails at the same frequency.
    let radio = SimulatedRadio::r2();
    let mut source = closed(&radio);
    source.set_converter_offset(CONVERTER_HZ)?;
    source.tune(SHORTWAVE_HZ)?;
    stall(&radio, Command::SetFreq, 1);
    assert_eq!(text(source.start()), refused);
    Ok(())
}

/// The requests of a start before reception: the rate table, the rate and
/// the frequency. Each one fails the start, and the receiver is released.
#[test]
fn configuration_errors_at_a_start_name_the_step_and_say_why() -> Result<(), SourceError> {
    // The rate table could not be read when the receiver was opened.
    let radio = SimulatedRadio::r2();
    stall(&radio, Command::GetSamplerates, 1);
    assert_eq!(
        text(closed(&radio).start()),
        format!("device open failed: Could not read the sample rates: {STALL}")
    );

    let radio = SimulatedRadio::r2();
    stall(&radio, Command::SetSamplerate, 1);
    assert_eq!(
        text(closed(&radio).start()),
        format!("device open failed: Could not set the sample rate: {STALL}")
    );

    let radio = SimulatedRadio::r2();
    stall(&radio, Command::SetFreq, 1);
    assert_eq!(
        text(closed(&radio).start()),
        format!("tune failed: 100.000 MHz: {STALL}")
    );

    // With a converter, the frequency in the text is the one on display,
    // not the one that the receiver was asked for.
    let radio = SimulatedRadio::r2();
    let mut source = closed(&radio);
    source.set_converter_offset(CONVERTER_HZ)?;
    source.tune(SHORTWAVE_HZ)?;
    stall(&radio, Command::SetFreq, 1);
    assert_eq!(
        text(source.start()),
        format!("tune failed: 14.200 MHz: {STALL}")
    );

    // The frequency is not taken, and then antenna power cannot be
    // confirmed off while the receiver is released.
    let radio = SimulatedRadio::r2();
    stall(&radio, Command::SetFreq, 1);
    stall(&radio, Command::GpioWrite, 2);
    assert_eq!(
        text(closed(&radio).start()),
        format!(
            "tune failed: 100.000 MHz: {STALL}. Receiver cleanup failed. read failed: Airspy \
             bias-T OFF unconfirmed after retry ({STALL}). Antenna power may still be on"
        )
    );
    Ok(())
}

#[test]
fn antenna_power_errors_say_why() -> Result<(), SourceError> {
    // Bias-T ON stalls, and the adapter switches power off.
    let radio = SimulatedRadio::r2();
    let mut source = play(&radio, named(&radio), f64::from(PLAYING_HZ))?;
    stall(&radio, Command::GpioWrite, 1);
    assert_eq!(
        text(source.set_bias_tee(true)),
        format!("Airspy bias-T enable failed ({STALL}), bias-T switched off")
    );

    // Bias-T OFF stalls too, and again when it is retried.
    let radio = SimulatedRadio::r2();
    let mut source = play(&radio, named(&radio), f64::from(PLAYING_HZ))?;
    stall(&radio, Command::GpioWrite, 3);
    assert_eq!(
        text(source.set_bias_tee(true)),
        format!(
            "Airspy bias-T enable failed ({STALL}), Airspy bias-T OFF unconfirmed after retry \
             ({STALL}). Antenna power may still be on"
        )
    );
    Ok(())
}

#[test]
fn stop_errors_say_why_for_each_different_off_failure() -> Result<(), SourceError> {
    // The owner's receiver-OFF request fails.
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio)?;
    radio.fail_next(Command::ReceiverMode, TransferError::Fault);
    assert_eq!(
        text(source.stop()),
        format!("read failed: Airspy RX shutdown failed (receiver OFF unconfirmed ({FAULT}))")
    );

    // The stream ends by itself and its own OFF request stalls. Then the
    // owner's request fails in another way, and the report has both.
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio)?;
    radio.fail_next(Command::ReceiverMode, TransferError::Stall);
    radio.fail_next(Command::ReceiverMode, TransferError::Fault);
    radio.fail_stream(TransferError::Disconnected);
    wait_for_the_readers_off(&radio, &source);
    assert_eq!(
        text(source.stop()),
        format!("{UNPLUGGED} (receiver OFF unconfirmed ({FAULT}). first OFF failure ({STALL}))")
    );

    // Both requests fail in the same way, and the report says it once.
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio)?;
    radio.fail_next(Command::ReceiverMode, TransferError::Fault);
    radio.fail_next(Command::ReceiverMode, TransferError::Fault);
    radio.fail_stream(TransferError::Disconnected);
    wait_for_the_readers_off(&radio, &source);
    assert_eq!(
        text(source.stop()),
        format!("{UNPLUGGED} (receiver OFF unconfirmed ({FAULT}))")
    );
    Ok(())
}

#[test]
fn a_stop_that_cannot_confirm_antenna_power_off_says_so() -> Result<(), SourceError> {
    const POWER: &str = "Airspy bias-T OFF unconfirmed after retry";
    const WARNING: &str = "Antenna power may still be on";

    // Bias-T is on, and OFF stalls twice at the stop.
    let radio = SimulatedRadio::r2();
    let mut source = play(&radio, named(&radio), f64::from(PLAYING_HZ))?;
    source.set_bias_tee(true)?;
    stall(&radio, Command::GpioWrite, 2);
    assert_eq!(
        text(source.stop()),
        format!("read failed: {POWER} ({STALL}). {WARNING}")
    );

    // Receiver OFF fails as well. The two are reported side by side.
    let radio = SimulatedRadio::r2();
    let mut source = play(&radio, named(&radio), f64::from(PLAYING_HZ))?;
    source.set_bias_tee(true)?;
    stall(&radio, Command::GpioWrite, 2);
    radio.fail_next(Command::ReceiverMode, TransferError::Fault);
    assert_eq!(
        text(source.stop()),
        format!(
            "read failed: {POWER} ({STALL}). {WARNING}. Airspy RX shutdown failed (receiver \
             OFF unconfirmed ({FAULT}))"
        )
    );
    Ok(())
}
