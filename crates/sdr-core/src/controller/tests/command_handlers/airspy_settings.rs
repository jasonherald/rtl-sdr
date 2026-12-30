use super::*;

// ── Airspy pre-start / post-start settings mapping (#848 / PR #850) ──

#[test]
fn airspy_pre_start_applies_mode_and_gain_as_one_edit() {
    let (dsp_tx, _rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx).unwrap();
    state.rtl.tuner_agc_auto = false;
    state.rtl.tuner_gain_tenths_db = 149; // A fractional RTL preference must not leak.
    let mut source = RecordingSource::default();
    super::super::source::airspy_pre_start_settings(&state, &mut source).expect("valid offset");
    // Manual mode (AGC off) and the Airspy's own step, in one edit: the
    // adapter restores a refused edit to the last profile that it
    // confirmed, so two calls could leave the mode of one profile with the
    // gain of another. The tenths map to the 0-21 linearity ladder inside
    // the source.
    let calls = source.gain_calls();
    assert_eq!(calls.profiles(), [(true, 140)]);
    assert_eq!(calls.separate(), (vec![], vec![]));
}

#[test]
fn airspy_pre_start_respects_agc_auto() {
    let (dsp_tx, _rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx).unwrap();
    state.gain.airspy.agc = crate::messages::AgcType::Hardware;
    let mut source = RecordingSource::default();
    super::super::source::airspy_pre_start_settings(&state, &mut source).expect("valid offset");
    let calls = source.gain_calls();
    assert_eq!(
        calls.profiles(),
        [(false, 140)],
        "hardware AGC → manual=false"
    );
    assert_eq!(calls.separate(), (vec![], vec![]));
}

#[test]
fn airspy_replay_applies_persisted_bias_tee() {
    let (dsp_tx, rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.airspy.unit = crate::messages::AirspyUnit::Serial(airspy_serial(123));
    state.bias.preferences.airspy.insert(airspy_serial(123));
    let mut source = RecordingSource::default();
    let bias = std::sync::Arc::clone(&source.bias);
    super::super::bias::prepare_airspy(&state, &mut source).unwrap();
    assert_eq!(*bias.lock().unwrap(), vec![true]);
    // Success path emits no error event.
    assert!(
        !matches!(rx.try_recv(), Ok(DspToUi::Error(_))),
        "no error toast on successful bias replay"
    );
}

#[test]
fn pre_start_settings_replay_converter_offset_on_both_sources() {
    // #848 phase 4: the persisted upconverter offset must reach the
    // source before start() on both USB source flavors.
    let (dsp_tx, _rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx).unwrap();
    state.converter_offset_hz = 120_000_000.0;
    let mut source = RecordingSource::default();
    let offsets = std::sync::Arc::clone(&source.offsets);
    super::super::source::airspy_pre_start_settings(&state, &mut source).expect("valid offset");
    super::super::source::rtl_sdr_pre_start_settings(&state, &mut source);
    assert_eq!(*offsets.lock().unwrap(), vec![120_000_000.0, 120_000_000.0]);
}

#[test]
fn handle_set_converter_offset_persists_and_forwards_live() {
    let (dsp_tx, _rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    let source = RecordingSource::default();
    let offsets = std::sync::Arc::clone(&source.offsets);
    state.source = Some(Box::new(source));
    super::super::source::handle_set_converter_offset(&mut state, &dsp_tx, 125_000_000.0);
    assert!((state.converter_offset_hz - 125_000_000.0).abs() < f64::EPSILON);
    assert_eq!(*offsets.lock().unwrap(), vec![125_000_000.0]);
}

#[test]
fn airspy_converter_keeps_entry_click_and_one_hz_nudge_in_rf_units() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::Airspy;
    // A closed Airspy runs the same translation and range check without USB I/O.
    state.source = Some(Box::new(sdr_source_airspy::AirspySource::new()));
    handle_command(&mut state, &tx, UiToDsp::SetConverterOffset(120_000_000.0));
    handle_command(&mut state, &tx, tune_request(4_235_000.0));
    handle_command(&mut state, &tx, UiToDsp::SetVfoOffset(500.0));
    assert_eq!(state.center_freq, 4_235_000.0);
    assert_eq!(state.center_freq + state.channel.vfo_offset, 4_235_500.0);
    handle_command(&mut state, &tx, tune_request(4_235_501.0));
    assert_eq!(state.center_freq, 4_235_501.0);
    assert_eq!(state.channel.vfo_offset, 0.0);
    assert_eq!(state.converter_offset_hz, 120_000_000.0);
    assert!(!rx.try_iter().any(|msg| matches!(msg, DspToUi::Error(_))));
}

#[test]
fn handle_command_routes_set_converter_offset() {
    // Codacy round 1 on PR #851: exercise the actual dispatch arm,
    // not just the extracted handler, so a broken match arm can't
    // hide behind direct-call tests.
    let (dsp_tx, _rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    let source = RecordingSource::default();
    let offsets = std::sync::Arc::clone(&source.offsets);
    state.source = Some(Box::new(source));
    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::SetConverterOffset(120_000_000.0),
    );
    assert!((state.converter_offset_hz - 120_000_000.0).abs() < f64::EPSILON);
    assert_eq!(*offsets.lock().unwrap(), vec![120_000_000.0]);
}

#[test]
fn handle_set_converter_offset_rolls_back_state_on_live_rejection() {
    // CR round 4 on PR #851: a live rejection must not leave DspState
    // at the new offset — the pre-start handlers replay it, so later
    // starts would retry the rejected configuration.
    /// The offset already committed before the test dispatch — a
    /// `SpyVerter`'s +120 MHz.
    const ESTABLISHED_OFFSET_HZ: f64 = 120_000_000.0;
    /// The offset the fake source refuses; the value itself is
    /// irrelevant (the source rejects unconditionally).
    const REJECTED_OFFSET_HZ: f64 = -300_000_000.0;
    let (dsp_tx, rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.converter_offset_hz = ESTABLISHED_OFFSET_HZ;
    state.source = Some(Box::new(OffsetRejectingSource));
    super::super::source::handle_set_converter_offset(&mut state, &dsp_tx, REJECTED_OFFSET_HZ);
    assert!(
        (state.converter_offset_hz - ESTABLISHED_OFFSET_HZ).abs() < f64::EPSILON,
        "state keeps the previous offset after a live rejection"
    );
    // And the user hears about it.
    let toast = rx
        .try_iter()
        .find(|m| matches!(m, DspToUi::Error(_)))
        .expect("error toast dispatched");
    assert!(matches!(toast, DspToUi::Error(msg) if msg.contains("offset")));
    assert!(matches!(
        rx.try_recv(),
        Ok(DspToUi::ConverterOffsetApplied {
            requested_hz: REJECTED_OFFSET_HZ,
            active_hz: ESTABLISHED_OFFSET_HZ,
        })
    ));
}

// ── Airspy serial selection + device-reported rates (#848 phase 5) ──

#[test]
fn handle_command_routes_set_airspy_device_serial() {
    const SERIAL: u64 = 0x1A2B_3C4D_5E6F_7788;
    let (dsp_tx, _rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::SetAirspyUnit(crate::messages::AirspyUnit::Serial(airspy_serial(SERIAL))),
    );
    assert_eq!(
        state.airspy.unit,
        crate::messages::AirspyUnit::Serial(airspy_serial(SERIAL))
    );
    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::SetAirspyUnit(crate::messages::AirspyUnit::FirstAvailable),
    );
    assert_eq!(
        state.airspy.unit,
        crate::messages::AirspyUnit::FirstAvailable
    );
}

#[test]
fn rtl_sdr_failed_live_rate_write_retries_the_selection_on_next_play() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::RtlSdr;
    state.rates.configured = 2_400_000.0;
    state.sample_rate = state.rates.configured;
    state.running = true;
    state.source = Some(Box::new(RecordingSource {
        rate_error: Some("USB stalled"),
        ..Default::default()
    }));
    state.source_factory = Some(|_| {
        Box::new(recording_acars::MiniLikeSource {
            rate: 2_400_000.0,
            rates: &[1_024_000.0, 2_400_000.0],
        })
    });
    state.sink.slot = AudioSinkSlot::network("127.0.0.1", 0, sdr_types::Protocol::TcpClient);
    handle_command(&mut state, &tx, rate_request(0, 1_024_000.0));
    assert!(
        rx.try_iter()
            .any(|m| matches!(m, DspToUi::Error(message) if message.contains("USB stalled")))
    );
    assert!(state.running);
    assert_eq!(state.sample_rate, 2_400_000.0);
    handle_command(&mut state, &tx, UiToDsp::Stop);
    handle_command(&mut state, &tx, UiToDsp::Start);
    assert!(state.running);
    assert_eq!(state.sample_rate, 1_024_000.0);
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

#[test]
fn start_epilogue_reports_device_sample_rates() {
    // The post-start epilogue must surface the opened device's
    // firmware rate table so the UI can swap its static model for
    // the real one (R2 vs Mini report different lists).
    let (dsp_tx, rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.source = Some(Box::new(RecordingSource::default()));
    super::super::source::send_started_device_info(&state, &dsp_tx);
    let (rates, current_hz) = rx
        .try_iter()
        .find_map(|m| match m {
            DspToUi::SampleRateList {
                rates, current_hz, ..
            } => Some((rates, current_hz)),
            _ => None,
        })
        .expect("SampleRateList emitted");
    // RecordingSource reports a single 2.5 Msps rate.
    assert_eq!(rates, vec![2_500_000.0]);
    // The current rate is the frontend's actual running rate.
    assert!(current_hz > 0.0);
}
