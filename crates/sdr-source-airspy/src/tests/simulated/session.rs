//! What a start and a stop send to the receiver, and what a failed start
//! leaves behind (#1107).
use super::*;
use libairspy_rs::commands::ReceiverMode;

/// The steps of a start whose order matters, as the receiver saw them.
/// Receiver OFF is left out: the driver decides when it confirms that.
fn start_steps(radio: &SimulatedRadio) -> Vec<&'static str> {
    let mut steps: Vec<_> = radio
        .requests()
        .iter()
        .filter_map(|request| match request.command {
            Command::SetSamplerate
            | Command::SetFreq
            | Command::SetVgaGain
            | Command::SetMixerGain
            | Command::SetLnaGain
            | Command::SetMixerAgc
            | Command::SetLnaAgc => Some("configure"),
            Command::GpioWrite if request.value == 0 => Some("bias off"),
            Command::GpioWrite => Some("bias on"),
            Command::ReceiverMode if request.value == ReceiverMode::Rx as u16 => Some("rx"),
            _ => None,
        })
        .collect();
    steps.dedup();
    steps
}

fn receiver_modes(radio: &SimulatedRadio) -> Vec<u16> {
    requests_of(radio, Command::ReceiverMode)
        .map(|request| request.value)
        .collect()
}

#[test]
fn start_orders_configure_bias_off_rx_bias_on() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = named(&radio);
    source.set_bias_tee(true)?;
    source.start()?;
    assert_eq!(
        start_steps(&radio),
        ["configure", "bias off", "rx", "bias on"]
    );
    source.stop()?;
    assert_eq!(antenna_power(&radio), [false, true, false]);
    assert_eq!(
        receiver_modes(&radio).last(),
        Some(&(ReceiverMode::Off as u16))
    );
    Ok(())
}

#[test]
fn start_without_bias_leaves_antenna_power_off() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = named(&radio);
    source.start()?;
    assert_eq!(start_steps(&radio), ["configure", "bias off", "rx"]);
    source.stop()?;
    assert_eq!(antenna_power(&radio), [false]);
    Ok(())
}

#[test]
fn start_with_bias_drops_the_host_backlog_before_the_first_sample() -> Result<(), SourceError> {
    for (bias, settling) in [(false, SETTLING_BLOCKS), (true, POWERED_SETTLING_BLOCKS)] {
        let radio = SimulatedRadio::r2();
        let mut source = named(&radio);
        source.set_bias_tee(bias)?;
        source.start()?;
        radio.queue_blocks(settling + 1);
        assert_eq!(
            pairs_until_the_stream_ends(&radio, &mut source),
            BLOCK_PAIRS,
            "bias {bias}"
        );
        source.stop()?;
    }
    Ok(())
}

#[test]
fn start_in_agc_sets_the_gain_baseline_and_then_enables_both_agcs() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = closed(&radio);
    source.set_gain_mode(false)?;
    source.start()?;
    assert_eq!(settings(&radio, Command::SetLnaAgc), [0, 1]);
    assert_eq!(settings(&radio, Command::SetMixerAgc), [0, 1]);
    source.stop()
}

#[test]
fn start_opens_only_the_selected_unit() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = closed(&radio);
    source.set_device_serial(Some(unit(radio.serial() + 1)));
    assert!(matches!(source.start(), Err(SourceError::OpenFailed(_))));
    assert_eq!(radio.requests(), [], "another unit must not be opened");
    assert!(source.device.is_none() && source.stream.is_none());
    source.set_device_serial(Some(unit(radio.serial())));
    source.start()?;
    receive(&radio, &mut source)?;
    source.stop()
}

/// One step of a start that fails, and the error that the start returns.
#[derive(Clone, Copy)]
struct FailedStep {
    command: Command,
    /// How many requests in a row fail.
    failures: usize,
    is_expected: fn(&SourceError) -> bool,
}

/// Every step up to the start of RX.
const FAILED_STEPS: [FailedStep; 5] = [
    FailedStep {
        command: Command::SetSamplerate,
        failures: 1,
        is_expected: |e| matches!(e, SourceError::OpenFailed(_)),
    },
    FailedStep {
        command: Command::SetFreq,
        failures: 1,
        is_expected: |e| matches!(e, SourceError::TuneFailed(_)),
    },
    FailedStep {
        command: Command::SetVgaGain,
        failures: 1,
        is_expected: |e| matches!(e, SourceError::OpenFailed(why) if why.contains("Could not set the gain")),
    },
    FailedStep {
        command: Command::GpioWrite,
        // Bias-T OFF is retried once before the start gives up.
        failures: 2,
        is_expected: |e| matches!(e, SourceError::AntennaPower { state: PowerState::Unknown, cause } if cause.contains("OFF unconfirmed")),
    },
    FailedStep {
        command: Command::ReceiverMode,
        failures: 1,
        is_expected: |e| matches!(e, SourceError::OpenFailed(why) if why.contains("Could not start reception")),
    },
];

/// A unit with bias-T requested, after a start that failed at `step`.
fn failed_start(radio: &SimulatedRadio, step: FailedStep) -> AirspySource {
    let mut source = named(radio);
    source.set_bias_tee(true).expect("stored");
    for _ in 0..step.failures {
        radio.fail_next(step.command, TransferError::Stall);
    }
    let error = source.start().expect_err("failed step");
    assert!((step.is_expected)(&error), "{:?}: {error}", step.command);
    source
}

#[test]
fn start_failure_releases_the_handle() -> Result<(), SourceError> {
    for step in FAILED_STEPS {
        let radio = SimulatedRadio::r2();
        let mut source = failed_start(&radio, step);
        let command = step.command;
        assert!(source.device.is_none(), "{command:?}");
        assert!(source.stream.is_none() && source.gain.confirmed.is_none());
        // Nothing may be left switched on at a receiver that is not in use.
        assert!(!antenna_power(&radio).contains(&true), "{command:?}");
        assert_eq!(
            receiver_modes(&radio).last(),
            Some(&(ReceiverMode::Off as u16)),
            "{command:?}"
        );
        // The radio serves one stream at a time, and the source one session.
        source.start()?;
        source.stop()?;
    }
    Ok(())
}

#[test]
fn stop_after_failed_start_is_clean() {
    for step in FAILED_STEPS {
        let radio = SimulatedRadio::r2();
        let mut source = failed_start(&radio, step);
        radio.take_requests();
        source.stop().expect("nothing to stop");
        assert_eq!(radio.requests(), [], "no session to send anything to");
        assert!(matches!(
            source.read_samples(&mut [Complex::default()], Duration::ZERO),
            Err(SourceError::NotRunning)
        ));
    }
}

/// Only the session that is running counts in the loss report. A stop keeps
/// the report, and the next start begins a new one.
#[test]
fn each_session_reports_its_own_queue_loss() -> Result<(), SourceError> {
    const OVERFLOW_BLOCKS: usize = 2;
    let lost = IqLoss {
        driver: 0,
        bridge: (OVERFLOW_BLOCKS * BLOCK_PAIRS) as u64,
    };
    let radio = SimulatedRadio::r2();
    let mut source = closed(&radio);
    source.start()?;
    // Nothing reads, so the queue fills and the last blocks find no room.
    radio.queue_blocks(SETTLING_BLOCKS + BLOCK_CHANNEL_BOUND + OVERFLOW_BLOCKS);
    radio.fail_stream(TransferError::Stall);
    wait_for_the_end(&source);
    assert_eq!(source.iq_loss().expect("report").total(), lost);
    source.stop().expect_err("the unread failure");
    assert_eq!(source.iq_loss().expect("kept").total(), lost);
    source.start()?;
    assert_eq!(source.iq_loss().expect("new").total(), IqLoss::default());
    source.stop()
}
