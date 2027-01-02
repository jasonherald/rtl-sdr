//! Bias-T requests that the receiver does not acknowledge.

use super::*;
use sdr_types::PowerState;

#[test]
fn rejected_bias_write_is_unconfirmed_and_off_still_revokes_replay() {
    let (tx, rx) = mpsc::channel();
    let mut state = airspy_with_failing_bias(&tx, PowerState::Unknown, "GPIO stalled");
    let receiver = status(&rx);
    bias::toggle(&mut state, &tx, &receiver, true);
    assert_eq!(status(&rx).enabled, None);
    assert!(state.bias.preferences.airspy.is_empty());
    state.bias.preferences.airspy.insert(airspy_serial(1));
    bias::toggle(&mut state, &tx, &receiver, false);
    assert!(state.bias.preferences.airspy.is_empty());
    assert!(
        rx.try_iter()
            .any(|msg| matches!(msg, DspToUi::Error(e) if e.contains("GPIO stalled")))
    );
    stop_source(&mut state, &tx, Ended::StopCommand);
    assert!(state.source.is_none());
    assert!(
        rx.try_iter()
            .any(|msg| matches!(msg, DspToUi::ReceiverReleaseFailed(e) if e.contains("OFF unconfirmed") && e.contains("Airspy 00000000000000")))
    );
}

/// The serial of the Airspy whose bias-T requests fail.
const FAILING_UNIT: u64 = 1;

/// A playing Airspy, selected by serial, whose bias-T requests all fail
/// and leave antenna power in `state`. Its stop cannot confirm OFF either.
fn airspy_with_failing_bias(
    tx: &mpsc::Sender<DspToUi>,
    state: PowerState,
    cause: &'static str,
) -> DspState {
    let mut dsp = DspState::new(tx.clone()).unwrap();
    dsp.source_type = SourceType::Airspy;
    dsp.airspy.unit = AirspyUnit::Serial(airspy_serial(FAILING_UNIT));
    dsp.source = Some(Box::new(RecordingSource {
        bias_error: Some((state, cause)),
        stop_error: Some("bias-T OFF unconfirmed"),
        ..Default::default()
    }));
    dsp.running = true;
    bias::opened(&mut dsp, tx);
    dsp
}

/// What the switch shows and what the user is told after one toggle.
fn shown_and_said(rx: &mpsc::Receiver<DspToUi>) -> (Option<bool>, Vec<String>) {
    let messages: Vec<_> = rx.try_iter().collect();
    let shown = messages
        .iter()
        .rev()
        .find_map(|msg| match msg {
            DspToUi::BiasTeeStatus(status) => Some(status.enabled),
            _ => None,
        })
        .expect("controller acknowledged receiver");
    let said = messages
        .into_iter()
        .filter_map(|msg| match msg {
            DspToUi::Error(text) => Some(text),
            _ => None,
        })
        .collect();
    (shown, said)
}

/// The receiver confirmed OFF after the failed ON (#1057). The switch
/// shows off, and the message does not call the change unconfirmed.
#[test]
fn bias_enable_failure_with_confirmed_off_reports_off() {
    const CAUSE: &str =
        "Airspy bias-T could not be enabled (endpoint stalled), bias-T switched off";
    let (tx, rx) = mpsc::channel();
    let mut state = airspy_with_failing_bias(&tx, PowerState::Off, CAUSE);
    let receiver = status(&rx);
    bias::toggle(&mut state, &tx, &receiver, true);
    assert_eq!(shown_and_said(&rx), (Some(false), vec![CAUSE.to_owned()]));
    // The ON did not happen, so the unit gets no saved permission.
    assert!(state.bias.preferences.airspy.is_empty());
}

/// No request confirmed the state (#1057). The switch shows the unknown
/// state, whose next action is OFF, and the message says unconfirmed. A
/// stop that cannot confirm OFF still leaves its release warning.
#[test]
fn bias_off_unconfirmed_still_reports_unknown() {
    const CAUSE: &str = "Airspy bias-T OFF unconfirmed after retry (endpoint stalled). Antenna \
                         power may still be on";
    let (tx, rx) = mpsc::channel();
    let mut state = airspy_with_failing_bias(&tx, PowerState::Unknown, CAUSE);
    let receiver = status(&rx);
    for enabled in [true, false] {
        bias::toggle(&mut state, &tx, &receiver, enabled);
        assert_eq!(
            shown_and_said(&rx),
            (None, vec![format!("Bias-T change unconfirmed. {CAUSE}")]),
            "{enabled}"
        );
    }
    stop_source(&mut state, &tx, Ended::StopCommand);
    let warnings: Vec<_> = rx
        .try_iter()
        .filter_map(|msg| match msg {
            DspToUi::ReceiverReleaseFailed(text) => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(
        warnings,
        [format!(
            "Airspy {FAILING_UNIT:016X} shutdown failed. Bias-T OFF unconfirmed"
        )]
    );
}

/// An RTL-SDR sends no recovery OFF, so its failures never confirm OFF.
/// A failed ON leaves the switch unknown. A failed OFF does too, and it
/// leaves a release warning, because the GPIO can stay latched.
#[test]
fn a_failed_rtl_bias_request_is_never_shown_as_off() {
    const CAUSE: &str = "RTL-SDR bias-T request failed (LIBUSB_ERROR_PIPE)";
    const DONGLE: &str = "unit-A";
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::RtlSdr;
    attach(
        &mut state,
        &tx,
        RecordingSource {
            rtl_serial: Some(DONGLE),
            bias_error: Some((PowerState::Unknown, CAUSE)),
            ..Default::default()
        },
    );
    let receiver = status(&rx);
    bias::toggle(&mut state, &tx, &receiver, true);
    assert_eq!(
        shown_and_said(&rx),
        (None, vec![format!("Bias-T change unconfirmed. {CAUSE}")])
    );
    assert!(state.bias.preferences.rtl.is_empty());

    bias::toggle(&mut state, &tx, &receiver, false);
    let messages: Vec<_> = rx.try_iter().collect();
    let warning = format!("RTL-SDR {DONGLE} may still be powered. Bias-T OFF unconfirmed. {CAUSE}");
    assert!(
        messages
            .iter()
            .any(|msg| matches!(msg, DspToUi::ReceiverReleaseFailed(text) if *text == warning)),
        "{messages:?}"
    );
    assert!(matches!(
        messages.last(),
        Some(DspToUi::BiasTeeStatus(status)) if status.enabled.is_none()
    ));
}

/// A dongle without a serial of its own is switched off while it is still
/// held. The user reads that this was refused, and why.
#[test]
fn a_refused_release_of_an_unidentified_rtl_sdr_says_each_thing_once() {
    const CAUSE: &str = "RTL-SDR bias-T request failed (USB error: Pipe error)";
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).expect("a controller");
    state.source_type = SourceType::RtlSdr;
    attach(
        &mut state,
        &tx,
        RecordingSource {
            bias_error: Some((PowerState::Unknown, CAUSE)),
            ..Default::default()
        },
    );
    assert_eq!(status(&rx).rtl_serial, None);
    handle_command(&mut state, &tx, UiToDsp::Stop);
    let warnings = rx.try_iter().filter_map(|msg| match msg {
        DspToUi::ReceiverReleaseFailed(text) | DspToUi::Error(text) => Some(text),
        _ => None,
    });
    let warning = format!("Unidentified RTL-SDR shutdown failed. Bias-T OFF unconfirmed. {CAUSE}");
    assert_eq!(warnings.collect::<Vec<_>>(), [warning]);
    assert!(state.source.is_none());
}
