use super::*;

#[test]
fn airspy_wefax_live_rate_change_decimates_the_selected_rate() {
    let (mut state, tx, rx) = wefax_chart_in_progress();
    state.source_type = SourceType::Airspy;
    // The source only offers 2.5 MHz. Decimating for a 4 MHz request
    // would leave just 39,062.5 Hz for the 48 kHz WEFAX demodulator.
    handle_command(&mut state, &tx, rate_request(1, 4_000_000.0));
    let errors = error_messages(&rx);
    assert!(errors.is_empty(), "{errors:?}");
    assert!((state.frontend.sample_rate() - 2_500_000.0).abs() < f64::EPSILON);
    assert_eq!(state.frontend.decim_ratio(), 32);
    assert!((state.frontend.effective_sample_rate() - 78_125.0).abs() < f64::EPSILON);
}

#[test]
fn wefax_rejected_tune_keeps_chart_until_successful_retry() {
    let (mut state, tx, rx) = wefax_chart_in_progress();
    state.channel.vfo_offset = -850.0;
    state.source = Some(Box::new(RecordingSource {
        reject_tune: true,
        ..Default::default()
    }));
    handle_command(&mut state, &tx, tune_request(6_340_500.0));
    assert!(matches!(
        drain(&rx).as_slice(),
        [
            DspToUi::TuneResult {
                id: 42,
                result: Err(crate::messages::TuneRejection {
                    requested_hz: 6_340_500.0,
                    center_hz: 4_235_000.0,
                    vfo_hz: -850.0,
                }),
            },
            DspToUi::Error(_),
            DspToUi::VfoOffsetChanged(-850.0),
        ]
    ));
    assert!((state.center_freq - 4_235_000.0).abs() < f64::EPSILON);
    assert!((state.channel.vfo_offset + 850.0).abs() < f64::EPSILON);
    assert_wefax_chart(&state, true);

    state.source = Some(Box::new(RecordingSource::default()));
    handle_command(&mut state, &tx, tune_request(6_340_500.0));
    assert!((state.center_freq - 6_340_500.0).abs() < f64::EPSILON);
    assert!(matches!(
        drain(&rx).as_slice(),
        [
            DspToUi::TuneResult {
                id: 42,
                result: Ok(())
            },
            DspToUi::VfoOffsetChanged(0.0),
        ]
    ));
    assert_wefax_chart(&state, false);
}

#[test]
fn wefax_tune_compares_the_frequency_after_recentering() {
    let (mut state, tx, _rx) = wefax_chart_in_progress();
    handle_command(&mut state, &tx, tune_request(4_235_000.0));
    assert_wefax_chart(&state, true);
    state.channel.vfo_offset = -850.0;
    handle_command(&mut state, &tx, tune_request(4_234_150.0));
    assert_wefax_chart(&state, true);
    state.channel.vfo_offset = -850.0;
    handle_command(&mut state, &tx, tune_request(4_234_150.0));
    assert_wefax_chart(&state, false);
}

#[test]
fn wefax_vfo_and_converter_changes_reset_only_on_applied_changes() {
    let (mut state, tx, _rx) = wefax_chart_in_progress();
    handle_command(&mut state, &tx, UiToDsp::SetVfoOffset(0.0));
    assert_wefax_chart(&state, true);
    handle_command(&mut state, &tx, UiToDsp::SetVfoOffset(850.0));
    assert_wefax_chart(&state, false);

    let (mut state, tx, _rx) = wefax_chart_in_progress();
    state.source = Some(Box::new(OffsetRejectingSource));
    handle_command(&mut state, &tx, UiToDsp::SetConverterOffset(120_000_000.0));
    assert_wefax_chart(&state, true);
    state.source = Some(Box::new(RecordingSource::default()));
    handle_command(&mut state, &tx, UiToDsp::SetConverterOffset(120_000_000.0));
    assert_wefax_chart(&state, false);
}

#[test]
fn wefax_scanner_hop_resets_only_on_success() {
    for reject_tune in [true, false] {
        let (mut state, tx, _rx) = wefax_chart_in_progress();
        state.source = Some(Box::new(RecordingSource {
            reject_tune,
            ..Default::default()
        }));
        let hop = sdr_scanner::ScannerCommand::Retune {
            freq_hz: 9_110_000,
            demod_mode: sdr_types::DemodMode::Wefax,
            bandwidth: state.channel.bandwidth,
            ctcss: None,
            voice_squelch: None,
        };
        apply_scanner_commands(&mut state, &tx, vec![hop]);
        assert_wefax_chart(&state, reject_tune);
        let expected = if reject_tune {
            4_235_000.0
        } else {
            9_110_000.0
        };
        assert!((state.center_freq - expected).abs() < f64::EPSILON);
    }
}

#[test]
fn wefax_failed_hardware_recovery_rejects_the_pass_and_stops_the_source() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source = Some(Box::new(RecordingSource {
        fail_restore: true,
        ..Default::default()
    }));
    state.running = true;
    state.center_freq = 4_235_000.0;
    state.wefax.last_reported = Some(WefaxState::Imaging);
    handle_command(&mut state, &tx, UiToDsp::TrySatelliteTune(137_900_000.0));
    let events = drain(&rx);
    assert!(
        matches!(events.first(), Some(DspToUi::SatelliteTuneResult(Err(error)))
        if error.stops_playback())
    );
    assert!(matches!(events.last(), Some(DspToUi::SourceStopped(None))));
    assert!(!state.running && state.source.is_none());
    assert!((state.center_freq - 4_235_000.0).abs() < f64::EPSILON);
    assert!(state.wefax.handoff.is_none());
    assert!(state.wefax.last_reported.is_none());
}
