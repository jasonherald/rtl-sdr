use super::*;
mod airspy;
mod airspy_gain;
mod block_flow;
mod manual_tune;
mod power;
mod read_wait;
mod routing;
mod scanner_offset;

// Coverage for the #816 PR B command handlers CodeRabbit flagged as
// untested: the gain-index bounds fallback (which must not dispatch
// out-of-range indices to remote rtl_tcp servers) and the audio-sink
// swap lifecycle in `start_swapped_sink` (offline latch + status
// events).

/// Fake source for the gain-index bounds check: a configurable local
/// gain table, an optional `rtl_tcp` `Connected.gain_count`, and a
/// `set_gain_by_index` that always errors — so a `"Set gain failed"`
/// event is positive proof the command was dispatched to the source,
/// distinguishable from the `"out of range"` rejection that must
/// short-circuit before dispatch.
struct FakeGainSource {
    gains: Vec<i32>,
    rtl_tcp_gain_count: Option<u32>,
}

impl Source for FakeGainSource {
    fn name(&self) -> &'static str {
        "fake-gain"
    }
    fn start(&mut self) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn tune(&mut self, _frequency_hz: f64) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn sample_rates(&self) -> &[f64] {
        &[2_400_000.0]
    }
    fn sample_rate(&self) -> f64 {
        2_400_000.0
    }
    fn set_sample_rate(&mut self, _rate: f64) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn read_samples(
        &mut self,
        _output: &mut [Complex],
        _max_wait: std::time::Duration,
    ) -> Result<ReadOutcome, sdr_types::SourceError> {
        Ok(ReadOutcome::Idle)
    }
    fn gains(&self) -> &[i32] {
        &self.gains
    }
    fn set_gain_by_index(&mut self, _index: u32) -> Result<(), sdr_types::SourceError> {
        Err(sdr_types::SourceError::InvalidParameter("fake".to_string()))
    }
    fn rtl_tcp_connection_state(&self) -> Option<RtlTcpConnectionState> {
        self.rtl_tcp_gain_count
            .map(|gain_count| RtlTcpConnectionState::Connected {
                tuner_name: "R820T".to_string(),
                gain_count,
                codec: "None".to_string(),
                granted_role: None,
            })
    }
}

fn state_with_gain_source(
    gains: Vec<i32>,
    rtl_tcp_gain_count: Option<u32>,
) -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (dsp_tx, rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.source = Some(Box::new(FakeGainSource {
        gains,
        rtl_tcp_gain_count,
    }));
    (state, dsp_tx, rx)
}

fn error_messages(rx: &mpsc::Receiver<DspToUi>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let DspToUi::Error(msg) = ev {
            out.push(msg);
        }
    }
    out
}

#[test]
fn gain_index_rejected_by_local_table() {
    let (mut state, dsp_tx, rx) = state_with_gain_source(vec![0, 90, 496], None);
    handle_command(&mut state, &dsp_tx, UiToDsp::SetGainByIndex(3));
    let errs = error_messages(&rx);
    assert_eq!(errs.len(), 1, "expected exactly one rejection: {errs:?}");
    assert!(errs[0].contains("out of range"), "{errs:?}");
    // Persisted regardless — replay bounds-checks again at open time.
    assert_eq!(state.tuner_gain_index, Some(3));
}

#[test]
fn gain_index_falls_back_to_rtl_tcp_gain_count_for_rejection() {
    // Empty local table (rtl_tcp sources can't populate it) — the
    // Connected state's gain_count is the only source of truth.
    let (mut state, dsp_tx, rx) = state_with_gain_source(Vec::new(), Some(5));
    handle_command(&mut state, &dsp_tx, UiToDsp::SetGainByIndex(5));
    let errs = error_messages(&rx);
    assert_eq!(errs.len(), 1, "expected exactly one rejection: {errs:?}");
    assert!(
        errs[0].contains("out of range"),
        "index 5 must not be dispatched to a 5-gain server: {errs:?}"
    );
}

#[test]
fn gain_index_within_rtl_tcp_gain_count_is_dispatched() {
    let (mut state, dsp_tx, rx) = state_with_gain_source(Vec::new(), Some(5));
    handle_command(&mut state, &dsp_tx, UiToDsp::SetGainByIndex(4));
    let errs = error_messages(&rx);
    // The fake's set_gain_by_index always errors, so this message is
    // proof the in-range index reached the source.
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains("Set gain failed"), "{errs:?}");
}

#[test]
fn gain_index_unchecked_when_no_table_and_not_connected() {
    // Neither a local table nor a Connected rtl_tcp state: the
    // command goes through unchecked (the source may no-op or
    // surface a wire error later).
    let (mut state, dsp_tx, rx) = state_with_gain_source(Vec::new(), None);
    handle_command(&mut state, &dsp_tx, UiToDsp::SetGainByIndex(999));
    let errs = error_messages(&rx);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains("Set gain failed"), "{errs:?}");
}

// ─── start_swapped_sink lifecycle ───

fn network_statuses(rx: &mpsc::Receiver<DspToUi>) -> Vec<NetworkSinkStatus> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let DspToUi::NetworkSinkStatus(s) = ev {
            out.push(s);
        }
    }
    out
}

#[test]
fn sink_swap_while_stopped_emits_inactive_only() {
    let (dsp_tx, rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    assert!(!state.running);
    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::SetAudioSinkType(AudioSinkType::Network),
    );
    // Nothing is on the wire yet — the panel must not misreport a
    // not-yet-bound sink as Active.
    assert_eq!(network_statuses(&rx), vec![NetworkSinkStatus::Inactive]);
    assert!(!state.audio_sink_offline);
}

#[test]
fn sink_swap_while_running_success_emits_active_and_clears_latch() {
    let (dsp_tx, rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.running = true;
    state.audio_sink_offline = true; // stale latch from a prior failure
    "127.0.0.1".clone_into(&mut state.network_sink_host);
    state.network_sink_port = 0; // ephemeral bind always succeeds
    state.network_sink_protocol = sdr_types::Protocol::TcpClient;
    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::SetAudioSinkType(AudioSinkType::Network),
    );
    let statuses = network_statuses(&rx);
    assert!(
        matches!(&statuses[..], [NetworkSinkStatus::Active { .. }]),
        "{statuses:?}"
    );
    assert!(
        !state.audio_sink_offline,
        "successful start must clear the offline latch"
    );
}

#[test]
fn sink_swap_while_running_failure_latches_offline_and_emits_error() {
    // Occupy a port so the sink's TCP listener bind fails
    // deterministically.
    let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = blocker.local_addr().unwrap().port();

    let (dsp_tx, rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.running = true;
    "127.0.0.1".clone_into(&mut state.network_sink_host);
    state.network_sink_port = port;
    state.network_sink_protocol = sdr_types::Protocol::TcpClient;
    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::SetAudioSinkType(AudioSinkType::Network),
    );
    let statuses = network_statuses(&rx);
    assert!(
        matches!(&statuses[..], [NetworkSinkStatus::Error { .. }]),
        "{statuses:?}"
    );
    assert!(
        state.audio_sink_offline,
        "failed start must latch the write path off"
    );
    drop(blocker);
}

// ── Airspy pre-start / post-start settings mapping (#848 / PR #850) ──

/// Records every gain / mode / bias dispatch so the Airspy settings
/// helpers can be verified without hardware.
#[derive(Default)]
struct RecordingSource {
    start_error: Option<sdr_types::SourceError>,
    gain_error: Option<sdr_types::SourceError>,
    rtl_serial: Option<&'static str>,
    bias_error: Option<&'static str>,
    stop_error: Option<&'static str>,
    reject_tune: bool,
    fail_restore: bool,
    offset_error: Option<&'static str>,
    rate_error: Option<&'static str>,
    next_read: Option<Result<ReadOutcome, sdr_types::SourceError>>,
    rtl_tcp_status: Option<RtlTcpConnectionState>,
    gain_modes: std::sync::Arc<std::sync::Mutex<Vec<bool>>>,
    gains: std::sync::Arc<std::sync::Mutex<Vec<i32>>>,
    bias: std::sync::Arc<std::sync::Mutex<Vec<bool>>>,
    offsets: std::sync::Arc<std::sync::Mutex<Vec<f64>>>,
    tunes: std::sync::Arc<std::sync::Mutex<Vec<f64>>>,
    live_tunes: std::sync::Arc<std::sync::Mutex<Vec<f64>>>,
}

impl RecordingSource {
    fn check_restore(&self) -> Result<(), sdr_types::SourceError> {
        if self.fail_restore {
            return Err(sdr_types::SourceError::TuneRestoreFailed {
                tune: "PLL unlocked".into(),
                restore: "device lost".into(),
            });
        }
        Ok(())
    }
}

impl Source for RecordingSource {
    fn rtl_serial(&self) -> Option<&str> {
        self.rtl_serial
    }
    fn name(&self) -> &'static str {
        "recording"
    }
    fn rtl_tcp_connection_state(&self) -> Option<RtlTcpConnectionState> {
        self.rtl_tcp_status.clone()
    }
    fn tune_now(&mut self, freq: f64) -> Result<(), sdr_types::SourceError> {
        self.live_tunes.lock().unwrap().push(freq);
        if self
            .rtl_tcp_status
            .as_ref()
            .is_some_and(|s| !s.is_connected())
        {
            return Err(sdr_types::SourceError::NotRunning);
        }
        self.tune(freq)
    }
    fn start(&mut self) -> Result<(), sdr_types::SourceError> {
        self.start_error.take().map_or(Ok(()), Err)
    }
    fn stop(&mut self) -> Result<(), sdr_types::SourceError> {
        if let Some(error) = self.stop_error {
            return Err(sdr_types::SourceError::ReadFailed(error.into()));
        }
        Ok(())
    }
    fn tune(&mut self, frequency_hz: f64) -> Result<(), sdr_types::SourceError> {
        self.tunes.lock().unwrap().push(frequency_hz);
        self.check_restore()?;
        if self.reject_tune {
            return Err(sdr_types::SourceError::TuneFailed("rejected".into()));
        }
        Ok(())
    }
    fn sample_rates(&self) -> &[f64] {
        &[2_500_000.0]
    }
    fn sample_rate(&self) -> f64 {
        2_500_000.0
    }
    fn set_sample_rate(&mut self, _rate: f64) -> Result<(), sdr_types::SourceError> {
        if let Some(error) = self.rate_error {
            return Err(sdr_types::SourceError::InvalidParameter(error.into()));
        }
        self.check_restore()
    }
    fn read_samples(
        &mut self,
        _output: &mut [Complex],
        max_wait: Duration,
    ) -> Result<ReadOutcome, sdr_types::SourceError> {
        self.next_read.take().unwrap_or_else(|| {
            std::thread::sleep(max_wait);
            Ok(ReadOutcome::Idle)
        })
    }
    fn set_gain(&mut self, gain_tenths: i32) -> Result<(), sdr_types::SourceError> {
        self.gains.lock().unwrap().push(gain_tenths);
        self.gain_error.take().map_or(Ok(()), Err)
    }
    fn set_gain_mode(&mut self, manual: bool) -> Result<(), sdr_types::SourceError> {
        self.gain_modes.lock().unwrap().push(manual);
        Ok(())
    }
    fn set_bias_tee(&mut self, enabled: bool) -> Result<(), sdr_types::SourceError> {
        self.bias.lock().unwrap().push(enabled);
        if let Some(error) = self.bias_error {
            return Err(sdr_types::SourceError::TuneFailed(error.into()));
        }
        Ok(())
    }
    fn set_converter_offset(&mut self, offset_hz: f64) -> Result<(), sdr_types::SourceError> {
        self.offsets.lock().unwrap().push(offset_hz);
        if let Some(error) = self.offset_error {
            return Err(sdr_types::SourceError::TuneFailed(error.into()));
        }
        self.check_restore()
    }
}

#[test]
fn airspy_pre_start_dispatches_mode_before_gain() {
    let (dsp_tx, _rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx).unwrap();
    state.tuner_agc_auto = false;
    state.tuner_gain_tenths_db = 149; // A fractional RTL preference must not leak.
    let mut source = RecordingSource::default();
    let (modes, gains) = (
        std::sync::Arc::clone(&source.gain_modes),
        std::sync::Arc::clone(&source.gains),
    );
    super::super::source::airspy_pre_start_settings(&state, &mut source).expect("valid offset");
    // Manual mode (AGC off) then the persisted gain — order matters:
    // the composite gain write assumes AGCs are being disabled, and
    // the value maps to the 0-21 linearity ladder inside the source.
    assert_eq!(*modes.lock().unwrap(), vec![true]);
    assert_eq!(*gains.lock().unwrap(), vec![140]);
}

#[test]
fn airspy_pre_start_respects_agc_auto() {
    let (dsp_tx, _rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx).unwrap();
    state.gain.airspy.agc = crate::messages::AgcType::Hardware;
    let mut source = RecordingSource::default();
    let modes = std::sync::Arc::clone(&source.gain_modes);
    super::super::source::airspy_pre_start_settings(&state, &mut source).expect("valid offset");
    assert_eq!(
        *modes.lock().unwrap(),
        vec![false],
        "agc_auto → manual=false"
    );
}

#[test]
fn airspy_replay_applies_persisted_bias_tee() {
    let (dsp_tx, rx) = mpsc::channel();
    let mut state = DspState::new(dsp_tx.clone()).unwrap();
    state.airspy_unit = crate::messages::AirspyUnit::Serial(123);
    state.bias.preferences.airspy.insert(123);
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
    assert_eq!(state.center_freq + state.vfo_offset, 4_235_500.0);
    handle_command(&mut state, &tx, tune_request(4_235_501.0));
    assert_eq!(state.center_freq, 4_235_501.0);
    assert_eq!(state.vfo_offset, 0.0);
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

/// Source whose `set_converter_offset` always rejects — positive
/// proof the handler's state rollback runs on a live refusal.
struct OffsetRejectingSource;

impl Source for OffsetRejectingSource {
    fn name(&self) -> &'static str {
        "offset-rejecting"
    }
    fn sample_rates(&self) -> &[f64] {
        &[]
    }
    fn start(&mut self) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn read_samples(
        &mut self,
        _buf: &mut [Complex],
        _max_wait: std::time::Duration,
    ) -> Result<ReadOutcome, sdr_types::SourceError> {
        Ok(ReadOutcome::Idle)
    }
    fn sample_rate(&self) -> f64 {
        0.0
    }
    fn set_sample_rate(&mut self, _rate: f64) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn tune(&mut self, _frequency_hz: f64) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
    fn set_converter_offset(&mut self, _offset_hz: f64) -> Result<(), sdr_types::SourceError> {
        Err(sdr_types::SourceError::TuneFailed("rejected".into()))
    }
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
        UiToDsp::SetAirspyUnit(crate::messages::AirspyUnit::Serial(SERIAL)),
    );
    assert_eq!(
        state.airspy_unit,
        crate::messages::AirspyUnit::Serial(SERIAL)
    );
    handle_command(
        &mut state,
        &dsp_tx,
        UiToDsp::SetAirspyUnit(crate::messages::AirspyUnit::FirstAvailable),
    );
    assert_eq!(
        state.airspy_unit,
        crate::messages::AirspyUnit::FirstAvailable
    );
}

#[test]
fn rtl_sdr_failed_live_rate_write_retries_the_selection_on_next_play() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::RtlSdr;
    state.configured_sample_rate = 2_400_000.0;
    state.sample_rate = state.configured_sample_rate;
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
    state.audio_sink = AudioSinkSlot::network("127.0.0.1", 0, sdr_types::Protocol::TcpClient);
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

#[test]
fn refresh_airspy_devices_always_answers_with_a_list() {
    // Codacy round 1 on PR #852: the enumeration handler must answer
    // even when it finds nothing (no hardware in CI) or errors — the
    // UI is waiting to rebuild its combo either way.
    let (dsp_tx, rx) = mpsc::channel();
    handle_command(
        &mut DspState::new(dsp_tx.clone()).unwrap(),
        &dsp_tx,
        UiToDsp::RefreshAirspyDevices,
    );
    // The arrival IS the contract under test: CI runners have no
    // Airspy hardware, so the expected answer here is an empty list
    // — never silence. (With hardware attached the list carries the
    // real serials; both are valid.)
    let _scan = rx
        .try_iter()
        .find_map(|m| match m {
            DspToUi::AirspyDeviceList(serials) => Some(serials),
            _ => None,
        })
        .expect("AirspyDeviceList answered");
}

fn wefax_chart_in_progress() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.radio.set_mode(sdr_types::DemodMode::Wefax).unwrap();
    state.bandwidth = state.radio.demod_config().default_bandwidth;
    state.source = Some(Box::new(RecordingSource::default()));
    state.running = true;
    state.center_freq = 4_235_000.0;
    wefax_decode_tap(&mut state, &tx, 0);
    drain(&rx);
    state.wefax_last_state = Some(WefaxState::Imaging);
    let image = sdr_radio::wefax_image::WefaxImage::new().handle();
    image.write_line(0, 2, &[1, 2]);
    state.wefax_image = Some(image);
    (state, tx, rx)
}

fn assert_wefax_chart(state: &DspState, active: bool) {
    assert_eq!(state.wefax_decoder.is_some(), active);
    assert_eq!(state.wefax_presence.is_some(), active);
    assert_eq!(
        state.wefax_last_state,
        active.then_some(WefaxState::Imaging)
    );
    assert_eq!(
        state.wefax_image.as_ref().unwrap().snapshot().is_some(),
        active
    );
}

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
    state.vfo_offset = -850.0;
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
    assert!((state.vfo_offset + 850.0).abs() < f64::EPSILON);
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
    state.vfo_offset = -850.0;
    handle_command(&mut state, &tx, tune_request(4_234_150.0));
    assert_wefax_chart(&state, true);
    state.vfo_offset = -850.0;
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
            bandwidth: state.bandwidth,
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
    state.wefax_last_state = Some(WefaxState::Imaging);
    handle_command(&mut state, &tx, UiToDsp::TrySatelliteTune(137_900_000.0));
    let events = drain(&rx);
    assert!(
        matches!(events.first(), Some(DspToUi::SatelliteTuneResult(Err(error)))
        if error.stops_playback())
    );
    assert!(matches!(events.last(), Some(DspToUi::SourceStopped(None))));
    assert!(!state.running && state.source.is_none());
    assert!((state.center_freq - 4_235_000.0).abs() < f64::EPSILON);
    assert!(state.wefax_handoff.is_none());
    assert!(state.wefax_last_state.is_none());
}

#[test]
fn wefax_handoff_commits_the_frequency_and_discards_the_chart_only_on_success() {
    for reject_tune in [true, false] {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.source = Some(Box::new(RecordingSource {
            reject_tune,
            ..Default::default()
        }));
        state.running = true;
        state.center_freq = 4_235_000.0;
        state.vfo_offset = -850.0;
        state.wefax_last_state = Some(WefaxState::Imaging);
        let image = sdr_radio::wefax_image::WefaxImage::new();
        state.wefax_image = Some(image.handle());
        image.handle().write_line(0, 2, &[1, 2]);
        handle_command(&mut state, &tx, UiToDsp::TrySatelliteTune(137_900_000.0));

        let events = drain(&rx);
        if reject_tune {
            assert!(state.running && state.source.is_some());
            assert!(matches!(
                events.as_slice(),
                [DspToUi::SatelliteTuneResult(Err(
                    crate::messages::SatelliteTuneError::Source(_)
                ))]
            ));
            assert!(state.wefax_handoff.is_none());
            assert_eq!(state.wefax_last_state, Some(WefaxState::Imaging));
            assert!(image.handle().snapshot().is_some());
            assert!((state.center_freq - 4_235_000.0).abs() < f64::EPSILON);
            assert!((state.vfo_offset + 850.0).abs() < f64::EPSILON);
        } else {
            assert!(matches!(
                events.as_slice(),
                [
                    DspToUi::VfoOffsetAdjusted(0.0),
                    DspToUi::SatelliteTuneResult(Ok(()))
                ]
            ));
            assert!(state.wefax_handoff.is_some());
            wefax_decode_tap(&mut state, &tx, 0);
            assert!(state.wefax_decoder.is_none());
            assert!(state.wefax_last_state.is_none());
            assert!(image.handle().snapshot().is_none());
            assert!((state.center_freq - 137_900_000.0).abs() < f64::EPSILON);
            assert_wefax_return(&mut state, &tx, &rx);
        }
    }
}

fn assert_wefax_return(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    rx: &mpsc::Receiver<DspToUi>,
) {
    handle_command(state, tx, UiToDsp::ResetImagingDecoders);
    assert!(state.wefax_handoff.is_some());
    handle_command(state, tx, UiToDsp::RestoreSatelliteTune(14_230_000.0));
    assert!(matches!(
        drain(rx).as_slice(),
        [DspToUi::SatelliteTuneRestored]
    ));
    assert!((state.center_freq - 14_230_000.0).abs() < f64::EPSILON);
    assert!(state.wefax_handoff.is_none());
}

#[test]
fn wefax_return_keeps_denied_rtl_tcp_sessions_available_for_retry() {
    for denial in [
        RtlTcpConnectionState::ControllerBusy,
        RtlTcpConnectionState::AuthRequired,
        RtlTcpConnectionState::AuthFailed,
    ] {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.running = true;
        state.source_type = SourceType::RtlTcp;
        state.source = Some(Box::new(RecordingSource {
            rtl_tcp_status: Some(denial.clone()),
            next_read: Some(Err(sdr_types::SourceError::NotRunning)),
            ..Default::default()
        }));
        state.center_freq = 137_900_000.0;
        state.wefax_handoff = Some(WefaxHandoff::Tuned);
        handle_command(&mut state, &tx, UiToDsp::RestoreSatelliteTune(14_230_000.0));
        // A denial must be delivered even when the 500 ms status poll
        // is not yet due and the manager has already exited.
        state.rtl_tcp_poll_at = std::time::Instant::now() + RTL_TCP_STATE_POLL_INTERVAL;
        let fft = SharedFftBuffer::new(state.frontend.fft_size());
        process_iq_block(&mut state, &tx, &fft);
        poll_rtl_tcp_connection_state(&mut state, &tx);
        assert!(matches!(drain(&rx).as_slice(),
            [DspToUi::RtlTcpConnectionState(status)] if status == &denial));
        assert!(state.running && state.source.is_some());
        assert!(matches!(
            state.wefax_handoff,
            Some(WefaxHandoff::Reconnecting(14_230_000.0))
        ));
        assert_eq!(state.center_freq, 137_900_000.0);
    }
}

#[test]
fn wefax_rejected_return_tune_stops_playback_without_a_false_confirmation() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source = Some(Box::new(RecordingSource {
        reject_tune: true,
        ..Default::default()
    }));
    state.running = true;
    state.wefax_handoff = Some(WefaxHandoff::Tuned);
    state.center_freq = 137_900_000.0;
    handle_command(&mut state, &tx, UiToDsp::RestoreSatelliteTune(14_230_000.0));
    let events = drain(&rx);
    assert!(matches!(events.first(), Some(DspToUi::Error(msg))
        if msg.contains("restore 14230000 Hz") && msg.contains("rejected")));
    assert!(matches!(events.last(), Some(DspToUi::SourceStopped(None))));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DspToUi::SatelliteTuneRestored))
    );
    assert!(!state.running && state.wefax_handoff.is_none() && state.source.is_none());
    assert!((state.center_freq - 137_900_000.0).abs() < f64::EPSILON);
    handle_command(&mut state, &tx, UiToDsp::RestoreSatelliteTune(14_230_000.0));
    assert!(rx.try_recv().is_err());
}

#[test]
fn wefax_handoff_rejects_competing_decoder_locks_until_restored() {
    use crate::acars_airband_lock::AcarsEnableError;
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source = Some(Box::new(RecordingSource::default()));
    state.running = true;
    handle_command(&mut state, &tx, UiToDsp::TrySatelliteTune(137_900_000.0));
    let _ = drain(&rx);
    for reset in [UiToDsp::ResetWefaxDecoder, UiToDsp::ResetImagingDecoders] {
        handle_command(&mut state, &tx, reset);
        handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(true));
        handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(true));
        assert!(matches!(
            drain(&rx).as_slice(),
            [
                DspToUi::AcarsEnabledChanged(Err(AcarsEnableError::SatelliteActive)),
                DspToUi::Error(_),
                DspToUi::OrbcommEnabledChanged(false),
            ]
        ));
        assert!(state.acars_pre_lock.is_none() && state.orbcomm_pre_decim.is_none());
        assert!((state.center_freq - 137_900_000.0).abs() < f64::EPSILON);
    }
    assert_wefax_return(&mut state, &tx, &rx);
    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(true));
    assert!(state.acars_pre_lock.is_some());
}

#[test]
fn wefax_deferred_audio_requires_the_same_live_handoff_at_file_creation() {
    let dir = tempfile::tempdir().unwrap();
    for fail_read in [true, false] {
        let path = dir.path().join(format!("pass-{fail_read}.wav"));
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.source = Some(Box::new(RecordingSource {
            next_read: fail_read.then_some(Err(sdr_types::SourceError::NotRunning)),
            ..Default::default()
        }));
        state.running = true;
        handle_command(&mut state, &tx, UiToDsp::TrySatelliteTune(137_900_000.0));
        if fail_read {
            let fft = SharedFftBuffer::new(state.frontend.fft_size());
            process_iq_block(&mut state, &tx, &fft);
            assert!(!state.running);
        }
        assert!(matches!(
            rx.try_recv(),
            Ok(DspToUi::SatelliteTuneResult(Ok(())))
        ));
        handle_command(
            &mut state,
            &tx,
            UiToDsp::StartSatelliteAudioRecording(path.clone()),
        );
        assert_eq!(path.exists(), !fail_read);
        assert_eq!(state.audio_writer.is_some(), !fail_read);
        assert_eq!(
            drain(&rx)
                .iter()
                .any(|event| matches!(event, DspToUi::AudioRecordingStarted(_))),
            !fail_read
        );
    }
}

#[test]
fn wefax_source_loss_exports_only_rows_from_the_accepted_lrpt_pass() {
    const APID: u16 = 64;
    for initialized in [false, true] {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.running = true;
        state.source = Some(Box::new(RecordingSource {
            next_read: Some(Err(sdr_types::SourceError::NotRunning)),
            ..Default::default()
        }));
        let live = sdr_radio::lrpt_image::LrptImage::new();
        live.push_line(APID, &[55; 8]);
        let mut old = LrptDecoder::new(live.clone(), state.lrpt_downlink).unwrap();
        old.assembler_mut().place_mcu(APID, 0, 0, &[[90_u8; 8]; 8]);
        state.lrpt_decoder = Some(old);
        state.lrpt_image = Some(live.clone());
        handle_command(&mut state, &tx, UiToDsp::TrySatelliteTune(137_900_000.0));
        if initialized {
            handle_command(
                &mut state,
                &tx,
                UiToDsp::BeginLrptPass {
                    image: live.clone(),
                    from_wefax: true,
                },
            );
            assert!(state.lrpt_decoder.is_none());
            live.push_line(APID, &[200; 8]);
        }
        let fft = SharedFftBuffer::new(state.frontend.fft_size());
        process_iq_block(&mut state, &tx, &fft);
        let events = drain(&rx);
        assert!(matches!(
            events.first(),
            Some(DspToUi::SatelliteTuneResult(Ok(())))
        ));
        assert!(matches!(events.last(), Some(DspToUi::SourceStopped(image))
            if image.is_some() == initialized));
        if let Some(DspToUi::SourceStopped(Some(image))) = events.last() {
            let channel = image.snapshot_channel(APID).unwrap();
            assert!(channel.pixels.starts_with(&[200; 8]));
            assert!(!channel.pixels.contains(&55) && !channel.pixels.contains(&90));
        }
    }
}

#[test]
fn lrpt_source_loss_preserves_the_last_rows_for_export() {
    const APID: u16 = 64;
    for fail_read in [false, true] {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.running = true;
        state.source_type = SourceType::File;
        state.source = Some(Box::new(RecordingSource {
            next_read: Some(if fail_read {
                Err(sdr_types::SourceError::NotRunning)
            } else {
                Ok(ReadOutcome::EndOfStream)
            }),
            ..Default::default()
        }));
        let live = sdr_radio::lrpt_image::LrptImage::new();
        let mut decoder = LrptDecoder::new(live.clone(), state.lrpt_downlink).unwrap();
        decoder
            .assembler_mut()
            .place_mcu(APID, 0, 0, &[[200_u8; 8]; 8]);
        state.lrpt_decoder = Some(decoder);
        state.lrpt_image = Some(live.clone());
        let fft_shared = SharedFftBuffer::new(state.frontend.fft_size());
        process_iq_block(&mut state, &tx, &fft_shared);

        assert!(!state.running);
        assert_eq!(live.channel_apids(), [0_u16; 0]);
        let events = drain(&rx);
        assert!(
            matches!(events.last(), Some(DspToUi::SourceStopped(Some(pass)))
            if pass.snapshot_channel(APID).is_some_and(|channel| channel.pixels[0] == 200)),
            "missing LRPT pass on stop: {events:?}"
        );
        assert_eq!(
            events
                .iter()
                .any(|event| matches!(event, DspToUi::Error(_))),
            fail_read
        );
    }
}

#[test]
fn wefax_pass_stops_an_existing_scanner_only_after_acceptance() {
    for reject_tune in [true, false] {
        let (tx, _rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.source = Some(Box::new(RecordingSource {
            reject_tune,
            ..Default::default()
        }));
        state.running = true;
        handle_command(&mut state, &tx, UiToDsp::SetScannerEnabled(true));
        assert!(state.scanner.is_enabled());
        handle_command(&mut state, &tx, UiToDsp::TrySatelliteTune(137_900_000.0));
        assert_eq!(state.scanner.is_enabled(), reject_tune);
    }
}

#[test]
fn rejected_scanner_hop_does_not_advertise_an_unlocked_channel() {
    let (mut state, tx, rx) = wefax_chart_in_progress();
    state.source = Some(Box::new(RecordingSource {
        reject_tune: true,
        ..Default::default()
    }));
    let key = sdr_scanner::ChannelKey {
        name: "unavailable".into(),
        frequency_hz: 137_900_000,
    };
    state.scanner_channels = vec![sdr_scanner::ScannerChannel {
        key: key.clone(),
        demod_mode: sdr_types::DemodMode::Nfm,
        bandwidth: 12_500.0,
        ctcss: None,
        voice_squelch: None,
        priority: 0,
        dwell_ms: 500,
        hang_ms: 250,
    }];
    let hop = sdr_scanner::ScannerCommand::Retune {
        freq_hz: key.frequency_hz,
        demod_mode: sdr_types::DemodMode::Nfm,
        bandwidth: 12_500.0,
        ctcss: None,
        voice_squelch: None,
    };
    apply_scanner_commands(
        &mut state,
        &tx,
        vec![
            hop,
            sdr_scanner::ScannerCommand::ActiveChannelChanged(Some(key.clone())),
        ],
    );
    assert_eq!(state.radio.current_mode(), sdr_types::DemodMode::Wefax);
    assert_wefax_chart(&state, true);
    let events: Vec<_> = rx.try_iter().collect();
    assert!(
        events
            .iter()
            .any(|msg| matches!(msg,DspToUi::ScannerRetuneFailed(target) if *target == key))
    );
    assert!(!events.iter().any(|msg| matches!(
        msg,
        DspToUi::ScannerActiveChannelChanged { key: Some(_), .. }
    )));
}

fn lrpt_scanner_channels(dwell_ms: u32) -> [sdr_scanner::ScannerChannel; 2] {
    const HANG_MS: u32 = 250;
    [
        (137_900_000, sdr_types::DemodMode::Lrpt),
        (146_520_000, sdr_types::DemodMode::Nfm),
    ]
    .map(|(frequency_hz, demod_mode)| sdr_scanner::ScannerChannel {
        key: sdr_scanner::ChannelKey {
            name: frequency_hz.to_string(),
            frequency_hz,
        },
        demod_mode,
        bandwidth: sdr_radio::demod::default_bandwidth_for_mode(demod_mode).unwrap(),
        ctcss: None,
        voice_squelch: None,
        priority: 0,
        dwell_ms,
        hang_ms: HANG_MS,
    })
}

#[test]
fn lrpt_scanner_stops_on_lost_rtl_tune_without_publishing_the_failed_hop() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.running = true;
    state.source_type = SourceType::RtlSdr;
    state.source = Some(Box::new(RecordingSource {
        fail_restore: true,
        ..Default::default()
    }));
    let before = state.center_freq;
    handle_command(
        &mut state,
        &tx,
        UiToDsp::UpdateScannerChannels(lrpt_scanner_channels(500).to_vec()),
    );
    handle_command(&mut state, &tx, UiToDsp::SetScannerEnabled(true));
    let events = drain(&rx);
    assert!(!state.running && state.source.is_none());
    assert!(!state.scanner.is_enabled());
    assert!((state.center_freq - before).abs() < f64::EPSILON);
    assert!(events.iter().any(|msg| matches!(msg,
        DspToUi::ScannerTuneLost(text) if text.contains("PLL unlocked") && text.contains("device lost")
    )));
    assert!(matches!(events.last(), Some(DspToUi::SourceStopped(_))));
    assert!(!events.iter().any(|msg| matches!(
        msg,
        DspToUi::ScannerActiveChannelChanged { key: Some(_), .. }
    )));
}

#[test]
fn lrpt_failed_scanner_tune_ignores_old_carrier_until_a_successful_hop() {
    use sdr_scanner::{SETTLE_MS, ScannerEvent, ScannerState};
    const DWELL_MS: u32 = 500;
    // One sample per millisecond makes each tick duration exact.
    const TEST_RATE_HZ: u32 = 1_000;
    let (tx, _rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.running = true;
    state.source = Some(Box::new(RecordingSource {
        reject_tune: true,
        ..Default::default()
    }));
    let channels = lrpt_scanner_channels(DWELL_MS);
    handle_command(
        &mut state,
        &tx,
        UiToDsp::UpdateScannerChannels(channels.to_vec()),
    );
    handle_command(&mut state, &tx, UiToDsp::SetScannerEnabled(true));
    let tick = |state: &mut DspState, ms| {
        let cmds = state.scanner.handle_event(ScannerEvent::SampleTick {
            samples_consumed: ms * TEST_RATE_HZ / 1_000,
            sample_rate_hz: std::num::NonZeroU32::new(TEST_RATE_HZ).unwrap(),
        });
        apply_scanner_commands(state, &tx, cmds);
    };
    assert!(state.scanner_retune_failed);
    assert!(state.transcript_owner.is_none());
    scanner::deliver_carrier(&mut state, &tx, true);
    tick(&mut state, SETTLE_MS);
    scanner::deliver_carrier(&mut state, &tx, true);
    assert_eq!(state.scanner.state(), ScannerState::Dwelling);
    assert!(state.scanner_muted);
    state.source = Some(Box::new(RecordingSource::default()));
    tick(&mut state, DWELL_MS);
    assert!(!state.scanner_retune_failed);
    assert_eq!(
        state.transcript_owner.as_ref().unwrap().frequency_hz,
        channels[1].key.frequency_hz
    );
    assert_eq!(state.scanner.state(), ScannerState::Retuning);
    scanner::deliver_carrier(&mut state, &tx, true);
    tick(&mut state, SETTLE_MS);
    assert_eq!(state.scanner.state(), ScannerState::Listening);
    assert!(!state.scanner_muted);
}
