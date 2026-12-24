use super::*;
use crate::messages::{AirspyUnit, BiasTeeStatus};
use std::sync::{Arc, Mutex};

fn status(rx: &mpsc::Receiver<DspToUi>) -> BiasTeeStatus {
    rx.try_iter()
        .filter_map(|msg| match msg {
            DspToUi::BiasTeeStatus(status) => Some(status),
            _ => None,
        })
        .last()
        .expect("controller acknowledged receiver")
}

fn attach(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    mut source: RecordingSource,
) -> Arc<Mutex<Vec<bool>>> {
    let writes = Arc::clone(&source.bias);
    if state.source_type == SourceType::Airspy {
        bias::prepare_airspy(state, &mut source).unwrap();
    }
    state.source = Some(Box::new(source));
    state.running = true;
    bias::opened(state, tx);
    writes
}

#[test]
fn rtl_power_cannot_follow_a_switch_to_airspy() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::RtlSdr;
    let first = attach(
        &mut state,
        &tx,
        RecordingSource {
            rtl_serial: Some("A"),
            ..Default::default()
        },
    );
    let receiver = status(&rx);
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetBiasTee {
            receiver: receiver.clone(),
            enabled: true,
        },
    );
    assert_eq!(*first.lock().unwrap(), [false, true]);
    stop_source(&mut state, &tx);
    handle_command(&mut state, &tx, UiToDsp::SetSourceType(SourceType::Airspy));
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetAirspyUnit(AirspyUnit::Serial(1)),
    );
    let second = attach(&mut state, &tx, RecordingSource::default());
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetBiasTee {
            receiver,
            enabled: true,
        },
    );
    assert_eq!(*second.lock().unwrap(), [false]);
    assert_eq!(status(&rx).enabled, Some(false));
    stop_source(&mut state, &tx);
}

#[test]
fn rtl_replay_requires_a_matching_nonempty_serial() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    let saved = crate::messages::BiasPreferences {
        rtl: ["A".into()].into(),
        ..Default::default()
    };
    handle_command(&mut state, &tx, UiToDsp::RestoreBiasPreferences(saved));
    assert_eq!(status(&rx).enabled, Some(false));
    state.source_type = SourceType::RtlSdr;
    for (serial, expected) in [(Some("B"), false), (None, false), (Some("A"), true)] {
        let writes = attach(
            &mut state,
            &tx,
            RecordingSource {
                rtl_serial: serial,
                ..Default::default()
            },
        );
        assert_eq!(*writes.lock().unwrap(), [expected]);
        stop_source(&mut state, &tx);
    }
}

#[test]
fn airspy_authorization_is_per_serial_and_never_replayed_for_first_available() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    let a = AirspyUnit::Serial(1);
    let b = AirspyUnit::Serial(2);
    handle_command(&mut state, &tx, UiToDsp::SetAirspyUnit(a));
    bias::toggle(&mut state, &tx, &status(&rx), true);
    assert!(rx.try_iter().any(
        |msg| matches!(msg, DspToUi::BiasPreferencesChanged(prefs) if prefs.airspy.contains(&1))
    ));
    for (unit, on) in [(b, false), (a, true), (AirspyUnit::FirstAvailable, false)] {
        handle_command(&mut state, &tx, UiToDsp::SetAirspyUnit(unit));
        assert_eq!(status(&rx).enabled, Some(on));
        let writes = attach(&mut state, &tx, RecordingSource::default());
        assert_eq!(*writes.lock().unwrap(), [on]);
        stop_source(&mut state, &tx);
    }
    for invalid in [AirspyUnit::Invalid, AirspyUnit::Serial(0)] {
        handle_command(&mut state, &tx, UiToDsp::SetAirspyUnit(invalid));
        let mut source = RecordingSource::default();
        assert!(bias::prepare_airspy(&state, &mut source).is_err());
        assert!(source.bias.lock().unwrap().is_empty());
    }
}

#[test]
fn first_available_requires_the_current_live_session_and_rejects_queued_toggles() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    handle_command(&mut state, &tx, UiToDsp::SetSourceType(SourceType::Airspy));
    bias::toggle(&mut state, &tx, &status(&rx), true);
    assert_eq!(status(&rx).enabled, Some(false));
    let first = attach(&mut state, &tx, RecordingSource::default());
    let receiver = status(&rx);
    bias::toggle(&mut state, &tx, &receiver, true);
    assert_eq!(*first.lock().unwrap(), [false, true]);
    assert!(state.bias.preferences.airspy.is_empty());
    stop_source(&mut state, &tx);
    let next = attach(&mut state, &tx, RecordingSource::default());
    bias::toggle(&mut state, &tx, &receiver, true);
    assert_eq!(*next.lock().unwrap(), [false]);
    assert_eq!(status(&rx).enabled, Some(false));
}

#[test]
fn rejected_bias_write_is_unconfirmed_and_off_still_revokes_replay() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    state.airspy_unit = AirspyUnit::Serial(1);
    state.source = Some(Box::new(RecordingSource {
        bias_error: Some("GPIO stalled"),
        stop_error: Some("bias-T OFF unconfirmed"),
        ..Default::default()
    }));
    state.running = true;
    bias::opened(&mut state, &tx);
    let receiver = status(&rx);
    bias::toggle(&mut state, &tx, &receiver, true);
    assert_eq!(status(&rx).enabled, None);
    assert!(state.bias.preferences.airspy.is_empty());
    state.bias.preferences.airspy.insert(1);
    bias::toggle(&mut state, &tx, &receiver, false);
    assert!(state.bias.preferences.airspy.is_empty());
    assert!(
        rx.try_iter()
            .any(|msg| matches!(msg, DspToUi::Error(e) if e.contains("GPIO stalled")))
    );
    stop_source(&mut state, &tx);
    assert!(state.source.is_none());
    assert!(
        rx.try_iter()
            .any(|msg| matches!(msg, DspToUi::ReceiverReleaseFailed(e) if e.contains("OFF unconfirmed") && e.contains("Airspy 00000000000000")))
    );
}

#[test]
fn queued_unit_change_cannot_power_the_still_open_board() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    state.airspy_unit = AirspyUnit::Serial(11);
    let writes = attach(&mut state, &tx, RecordingSource::default());
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetAirspyUnit(AirspyUnit::Serial(22)),
    );
    let current = status(&rx);
    assert_eq!(current.unit, AirspyUnit::Serial(11));
    bias::toggle(&mut state, &tx, &current, true);
    assert_eq!(*writes.lock().unwrap(), [false]);
    assert!(state.bias.preferences.airspy.is_empty());
    stop_source(&mut state, &tx);
    assert_eq!(status(&rx).unit, AirspyUnit::Serial(22));
}

#[test]
fn hot_switch_reports_failed_cleanup_even_if_the_new_source_fails_to_open() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    state.airspy_unit = AirspyUnit::Serial(11);
    state.bias.preferences.airspy.insert(11);
    let writes = attach(
        &mut state,
        &tx,
        RecordingSource {
            stop_error: Some("bias-T OFF unconfirmed"),
            ..Default::default()
        },
    );
    assert_eq!(*writes.lock().unwrap(), [true]);
    state.file_path = std::path::PathBuf::new();
    handle_command(&mut state, &tx, UiToDsp::SetSourceType(SourceType::File));
    assert!(
        rx.try_iter()
            .any(|msg| matches!(msg, DspToUi::ReceiverReleaseFailed(e) if e.contains("OFF unconfirmed") && e.contains("Airspy 00000000000000")))
    );
    assert!(state.source.is_none());
    assert!(!state.running);
    assert!(state.bias.preferences.airspy.contains(&11));
}

#[test]
fn changing_rtl_bias_only_updates_the_authorized_dongle() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::RtlSdr;
    for (sn, enabled) in [
        (Some("A"), true),
        (Some("B"), true),
        (Some("A"), false),
        (None, true),
    ] {
        let writes = attach(
            &mut state,
            &tx,
            RecordingSource {
                rtl_serial: sn,
                ..Default::default()
            },
        );
        let current = status(&rx);
        assert_eq!(current.rtl_serial.as_deref(), sn);
        bias::toggle(&mut state, &tx, &current, enabled);
        assert_eq!(writes.lock().unwrap().last(), Some(&enabled));
        stop_source(&mut state, &tx);
        if sn.is_none() {
            assert_eq!(writes.lock().unwrap().last(), Some(&false));
        }
    }
    assert_eq!(state.bias.preferences.rtl, ["B".to_string()].into());
    let idle = status(&rx);
    assert!(idle.rtl_serial.is_none());
    bias::toggle(&mut state, &tx, &idle, true);
    assert_eq!(state.bias.preferences.rtl, ["B".to_string()].into());
    assert!(rx.try_iter().any(|m| matches!(m, DspToUi::Error(_))));
}

#[test]
fn shutdown_ack_follows_the_receiver_release_attempt_even_on_error() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    attach(
        &mut state,
        &tx,
        RecordingSource {
            stop_error: Some("OFF unconfirmed"),
            ..Default::default()
        },
    );
    let (reply, ack) = mpsc::channel();
    let (commands, queue) = mpsc::channel();
    commands.send(UiToDsp::Shutdown(reply)).unwrap();
    commands.send(UiToDsp::Stop).unwrap();
    drop(commands);
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    run_controller(&mut state, &tx, &queue, &fft);
    assert!(matches!(queue.try_recv(), Ok(UiToDsp::Stop)));
    let report = ack.try_recv().unwrap();
    assert!(
        report
            .release_failures
            .iter()
            .any(|message| message.contains("First available, session")
                && message.contains("OFF unconfirmed"))
    );
    assert!(!state.running && state.source.is_none());
    assert!(rx.try_iter().any(|msg| matches!(msg,
        DspToUi::ReceiverReleaseFailed(text) if text.contains("First available, session") && text.contains("OFF unconfirmed")
    )));
}

#[test]
fn stop_before_off_revokes_only_the_displayed_unit_and_never_writes_to_its_replacement() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    state.bias.preferences.airspy.extend([42, 43]);
    state.airspy_unit = AirspyUnit::Serial(42);
    attach(&mut state, &tx, RecordingSource::default());
    let receiver = status(&rx);
    handle_command(&mut state, &tx, UiToDsp::Stop);
    state.airspy_unit = AirspyUnit::Serial(43);
    let writes = attach(&mut state, &tx, RecordingSource::default());
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetBiasTee {
            receiver,
            enabled: false,
        },
    );
    assert_eq!(*writes.lock().unwrap(), [true]);
    assert!(rx.try_iter().any(
        |msg| matches!(msg, DspToUi::BiasPreferencesChanged(prefs) if prefs.airspy == [43].into())
    ));
    assert_eq!(
        state.bias.take_shutdown_report().preferences.airspy,
        [43].into()
    );
}

#[test]
fn live_rtl_losing_its_unique_serial_cannot_replay_a_previous_grant() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::RtlSdr;
    state.bias.preferences.rtl.insert("A".into());
    let named = || RecordingSource {
        rtl_serial: Some("A"),
        ..Default::default()
    };
    attach(&mut state, &tx, named());
    bias::toggle(&mut state, &tx, &status(&rx), true);
    assert!(state.bias.preferences.rtl.contains("A"));
    // A second dongle with the same serial now makes the identity ambiguous.
    state.source = Some(Box::new(RecordingSource::default()));
    bias::toggle(&mut state, &tx, &status(&rx), true);
    let unidentified = status(&rx);
    assert!(unidentified.rtl_serial.is_none());
    bias::toggle(&mut state, &tx, &unidentified, false);
    stop_source(&mut state, &tx);
    let writes = attach(&mut state, &tx, named());
    assert_eq!(*writes.lock().unwrap(), [false]);
}

#[test]
fn startup_cleanup_failure_identifies_the_receiver_and_preserves_the_start_error() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    state.airspy_unit = AirspyUnit::Serial(42);
    let mut source = RecordingSource {
        start_error: Some(sdr_types::SourceError::StartCleanupFailed {
            start: "RX failed".into(),
            cleanup: "OFF unconfirmed".into(),
        }),
        ..Default::default()
    };
    let error = source::start_configured_source(&mut state, &mut source, &tx).unwrap_err();
    assert_eq!(error, "RX failed");
    let report = state.bias.take_shutdown_report();
    assert!(
        matches!(rx.try_recv(), Ok(DspToUi::ReceiverReleaseFailed(warning))
        if warning.contains("Airspy 000000000000002A")
        && warning.contains("OFF unconfirmed")
        && report.release_failures.contains(&warning))
    );
}

#[test]
fn stale_rtl_off_after_stop_warns_through_quit_without_opening_the_device() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::RtlSdr;
    state.bias.preferences.rtl.insert("unit-A".into());
    let writes = attach(
        &mut state,
        &tx,
        RecordingSource {
            rtl_serial: Some("unit-A"),
            ..Default::default()
        },
    );
    let receiver = status(&rx);
    handle_command(&mut state, &tx, UiToDsp::Stop);
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetBiasTee {
            receiver,
            enabled: false,
        },
    );
    assert_eq!(*writes.lock().unwrap(), [true]);
    let report = state.bias.take_shutdown_report();
    assert!(report.preferences.rtl.is_empty());
    assert!(
        report
            .release_failures
            .iter()
            .any(|message| message.contains("unit-A") && message.contains("may still be powered"))
    );
    let events = drain(&rx);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, DspToUi::ReceiverReleaseFailed(_)))
    );
    assert!(
        matches!(events.last(), Some(DspToUi::BiasTeeStatus(status)) if status.enabled.is_none())
    );
}
