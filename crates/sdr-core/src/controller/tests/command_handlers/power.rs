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
    let generation = status(&rx).generation;
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetBiasTee {
            generation,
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
            generation,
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
    bias::toggle(&mut state, &tx, status(&rx).generation, true);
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
    bias::toggle(&mut state, &tx, status(&rx).generation, true);
    assert_eq!(status(&rx).enabled, Some(false));
    let first = attach(&mut state, &tx, RecordingSource::default());
    let generation = status(&rx).generation;
    bias::toggle(&mut state, &tx, generation, true);
    assert_eq!(*first.lock().unwrap(), [false, true]);
    assert!(state.bias.preferences.airspy.is_empty());
    stop_source(&mut state, &tx);
    let next = attach(&mut state, &tx, RecordingSource::default());
    bias::toggle(&mut state, &tx, generation, true);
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
    let generation = status(&rx).generation;
    bias::toggle(&mut state, &tx, generation, true);
    assert_eq!(status(&rx).enabled, None);
    assert!(state.bias.preferences.airspy.is_empty());
    state.bias.preferences.airspy.insert(1);
    bias::toggle(&mut state, &tx, generation, false);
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
    bias::toggle(&mut state, &tx, current.generation, true);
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
        bias::toggle(&mut state, &tx, current.generation, enabled);
        assert_eq!(writes.lock().unwrap().last(), Some(&enabled));
        stop_source(&mut state, &tx);
        if sn.is_none() {
            assert_eq!(writes.lock().unwrap().last(), Some(&false));
        }
    }
    assert_eq!(state.bias.preferences.rtl, ["B".to_string()].into());
    let idle = status(&rx);
    assert!(idle.rtl_serial.is_none());
    bias::toggle(&mut state, &tx, idle.generation, true);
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
    assert!(ack.try_recv().is_ok());
    assert!(!state.running && state.source.is_none());
    assert!(rx.try_iter().any(|msg| matches!(msg,
        DspToUi::ReceiverReleaseFailed(text) if text.contains("First available, session") && text.contains("OFF unconfirmed")
    )));
}
