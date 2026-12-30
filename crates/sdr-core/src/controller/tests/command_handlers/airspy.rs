use super::*;
use crate::messages::AirspyUnit;

#[test]
fn invalid_idle_offset_blocks_start_and_saved_power_until_corrected() {
    let (tx, _rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    state.airspy.unit = AirspyUnit::Serial(airspy_serial(42));
    state.bias.preferences.airspy.insert(airspy_serial(42));
    handle_command(&mut state, &tx, tune_request(100_000_000.0));
    handle_command(&mut state, &tx, UiToDsp::SetConverterOffset(-120_000_000.0));

    // Run the actual adapter's validation without ever opening hardware.
    let mut closed = sdr_source_airspy::AirspySource::new();
    closed.tune(state.center_freq).unwrap();
    let err = source::airspy_pre_start_settings(&state, &mut closed).unwrap_err();
    assert!(err.contains("is -20.000 MHz at the Airspy, below its 24 MHz limit"));
    let mut recorder = RecordingSource {
        offset_error: Some("invalid offset"),
        start_error: Some(sdr_types::SourceError::NotRunning),
        ..Default::default()
    };
    let err = source::start_configured_source(&mut state, &mut recorder, &tx).unwrap_err();
    assert_eq!(
        err,
        "Airspy stayed closed. Bias-T unchanged. Check frequency and Upconverter Offset. \
         invalid offset"
    );
    assert!(recorder.start_error.take().is_some(), "start was called");
    assert!(recorder.bias.lock().unwrap().is_empty());
    assert_eq!(state.converter_offset_hz, -120_000_000.0);
    assert!(!state.running);
    assert!(state.bias.preferences.airspy.contains(&airspy_serial(42)));

    handle_command(&mut state, &tx, tune_request(4_235_000.0));
    handle_command(&mut state, &tx, UiToDsp::SetConverterOffset(120_000_000.0));
    closed.tune(state.center_freq).unwrap();
    source::airspy_pre_start_settings(&state, &mut closed).unwrap();
    recorder.offset_error = None;
    source::start_configured_source(&mut state, &mut recorder, &tx).unwrap();
    assert_eq!(
        *recorder.offsets.lock().unwrap(),
        [-120_000_000.0, 120_000_000.0]
    );
    assert_eq!(*recorder.bias.lock().unwrap(), [true]);
}

#[test]
fn airspy_manual_confirmation_precedes_the_scan_reply() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    state.running = true;
    state.source = Some(Box::new(RecordingSource::default()));
    handle_command(&mut state, &tx, tune_request(107_000_000.0));
    handle_command(
        &mut state,
        &tx,
        UiToDsp::TryWefaxTune {
            id: 1,
            freq_hz: 4_235_000,
        },
    );
    let replies: Vec<_> = rx
        .try_iter()
        .filter(|event| {
            matches!(
                event,
                DspToUi::TuneResult { .. } | DspToUi::WefaxTuneResult { .. }
            )
        })
        .collect();
    assert!(
        matches!(
            replies.as_slice(),
            [
                DspToUi::TuneResult {
                    id: 42,
                    result: Ok(())
                },
                DspToUi::WefaxTuneResult {
                    id: 1,
                    result: Ok(()),
                    told: false,
                }
            ]
        ),
        "{replies:?}"
    );
}

#[test]
fn airspy_tune_refused_by_airband_lock_reports_the_held_tune() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    state.center_freq = 130_000_000.0;
    state.channel.vfo_offset = -750.0;
    state.acars.pre_lock = Some(test_pre_lock_snapshot());
    handle_command(&mut state, &tx, tune_request(107_000_000.0));
    let replies = drain(&rx);
    assert!(replies.iter().any(|event| matches!(
        event,
        DspToUi::TuneResult {
            id: 42,
            result: Err(crate::messages::TuneRejection {
                requested_hz: 107_000_000.0,
                center_hz: 130_000_000.0,
                vfo_hz: -750.0,
            }),
        }
    )));
    assert!(
        !replies
            .iter()
            .any(|event| matches!(event, DspToUi::TuneResult { result: Ok(()), .. }))
    );
    assert_eq!(state.center_freq, 130_000_000.0);
    assert_eq!(state.channel.vfo_offset, -750.0);
}

#[test]
fn rejected_manual_tune_keeps_the_previous_center_and_vfo() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    state.center_freq = 100_000_000.0;
    state.channel.vfo_offset = 500.0;
    state.running = true;
    state.source = Some(Box::new(RecordingSource {
        reject_tune: true,
        ..Default::default()
    }));
    handle_command(&mut state, &tx, tune_request(107_000_000.0));
    assert!(state.running && state.source.is_some());
    assert_eq!(state.center_freq, 100_000_000.0);
    assert_eq!(state.channel.vfo_offset, 500.0);
    assert!(rx.try_iter().any(|msg| matches!(
        msg,
        DspToUi::TuneResult {
            id: 42,
            result: Err(crate::messages::TuneRejection {
                requested_hz: 107_000_000.0,
                center_hz: 100_000_000.0,
                vfo_hz: 500.0,
            }),
        }
    )));
}

#[test]
fn failed_restore_stops_airspy_without_committing_the_change() {
    for command in [
        tune_request(107_000_000.0),
        UiToDsp::SetConverterOffset(120_000_000.0),
        rate_request(1, 10_000_000.0),
    ] {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.source_type = SourceType::Airspy;
        state.center_freq = 100_000_000.0;
        state.rates.configured = 2_500_000.0;
        state.sample_rate = 2_500_000.0;
        state.running = true;
        state.source = Some(Box::new(RecordingSource {
            fail_restore: true,
            ..Default::default()
        }));
        handle_command(&mut state, &tx, command);
        assert!(!state.running && state.source.is_none());
        assert_eq!(state.center_freq, 100_000_000.0);
        assert_eq!(state.converter_offset_hz, 0.0);
        assert_eq!(state.sample_rate, 2_500_000.0);
        assert!(
            rx.try_iter()
                .any(|msg| matches!(msg, DspToUi::Error(e) if e.contains("device lost")))
        );
    }
}

#[test]
fn matching_applied_rate_keeps_the_frontend_and_existing_decimation() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    state.rates.configured = 2_500_000.0;
    state.sample_rate = 2_500_000.0;
    state.frontend.set_decimation(1).unwrap();
    state.source = Some(Box::new(RecordingSource::default()));
    state.running = true;
    handle_command(&mut state, &tx, rate_request(1, 2_400_000.0));
    assert_eq!(state.sample_rate, 2_500_000.0);
    assert_eq!(state.rates.configured, state.sample_rate);
    assert_eq!(state.frontend.decim_ratio(), 1);
    assert!(
        !rx.try_iter()
            .any(|msg| matches!(msg, DspToUi::SampleRateChanged(_) | DspToUi::Error(_)))
    );
}

#[test]
fn failed_live_rate_write_keeps_rx_running_and_the_accepted_rate_for_next_play() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    state.sample_rate = 2_500_000.0;
    state.rates.configured = state.sample_rate;
    state.running = true;
    state.source = Some(Box::new(RecordingSource {
        rate_error: Some("USB stalled"),
        ..Default::default()
    }));
    handle_command(&mut state, &tx, rate_request(1, 10_000_000.0));
    assert!(
        rx.try_iter()
            .any(|msg| matches!(msg, DspToUi::Error(e) if e.contains("USB stalled")))
    );
    assert!(state.running && state.source.is_some());
    assert_eq!(state.sample_rate, 2_500_000.0);
    assert_eq!(state.rates.configured, state.sample_rate);
    assert!(rx.try_iter().any(|event| matches!(
        event,
        DspToUi::AirspyRateResult {
            accepted: false,
            current_hz: 2_500_000.0,
            id: crate::messages::RateEditId(1),
            ..
        }
    )));
    handle_command(&mut state, &tx, rate_request(2, f64::NAN));
    assert_eq!(state.rates.configured, state.sample_rate);
    handle_command(&mut state, &tx, UiToDsp::Stop);
    assert_eq!(state.rates.configured, 2_500_000.0);
    state.source_factory = Some(|_| Box::new(RecordingSource::default()));
    source::open_source(&mut state, &tx).unwrap();
    assert_eq!(state.sample_rate, 2_500_000.0);
}
