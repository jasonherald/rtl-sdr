use super::*;
mod airspy;
mod airspy_gain;
mod airspy_settings;
mod audio_outputs;
mod block_flow;
mod gain_index;
mod manual_tune;
mod power;
mod radio_settings;
mod read_wait;
mod routing;
mod scanner_offset;
mod sink_swap;
mod software_agc_gain;
mod start;
mod teardown;
mod tuner_range;
mod unit_scan;
mod wefax_handoff;
mod wefax_tune;
mod wideband_taps;

/// The serial of a selected Airspy. Zero is not one, and no test can pass it.
fn airspy_serial(number: u64) -> std::num::NonZeroU64 {
    std::num::NonZeroU64::new(number).expect("a nonzero serial")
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

/// Records every gain / mode / bias dispatch so the Airspy settings
/// helpers can be verified without hardware.
#[derive(Default)]
struct RecordingSource {
    start_error: Option<sdr_types::SourceError>,
    gain_error: Option<sdr_types::SourceError>,
    rtl_serial: Option<&'static str>,
    /// Fail every bias-T request, leaving antenna power in this state.
    bias_error: Option<(sdr_types::PowerState, &'static str)>,
    stop_error: Option<&'static str>,
    reject_tune: bool,
    /// Refuse every tune as outside the tuner's range.
    tune_refusal: Option<sdr_types::OutOfTunerRange>,
    fail_restore: bool,
    offset_error: Option<&'static str>,
    rate_error: Option<&'static str>,
    next_read: Option<Result<ReadOutcome, sdr_types::SourceError>>,
    rtl_tcp_status: Option<RtlTcpConnectionState>,
    /// Calls that set the gain mode alone: `true` is manual.
    gain_modes: std::sync::Arc<std::sync::Mutex<Vec<bool>>>,
    /// Calls that set the gain alone, in tenths of a dB.
    gains: std::sync::Arc<std::sync::Mutex<Vec<i32>>>,
    /// Calls that set mode and gain as one edit: `(manual, tenths)`. They
    /// are not in the two lists above, so a test can tell one edit from
    /// two calls.
    gain_profiles: std::sync::Arc<std::sync::Mutex<Vec<(bool, i32)>>>,
    bias: std::sync::Arc<std::sync::Mutex<Vec<bool>>>,
    offsets: std::sync::Arc<std::sync::Mutex<Vec<f64>>>,
    tunes: std::sync::Arc<std::sync::Mutex<Vec<f64>>>,
    live_tunes: std::sync::Arc<std::sync::Mutex<Vec<f64>>>,
}

/// The gain calls that a [`RecordingSource`] has recorded, to read after
/// the source has moved into the controller.
struct GainCalls {
    modes: std::sync::Arc<std::sync::Mutex<Vec<bool>>>,
    gains: std::sync::Arc<std::sync::Mutex<Vec<i32>>>,
    profiles: std::sync::Arc<std::sync::Mutex<Vec<(bool, i32)>>>,
}

impl GainCalls {
    /// The edits that set mode and gain together: `(manual, tenths)`.
    fn profiles(&self) -> Vec<(bool, i32)> {
        self.profiles.lock().unwrap().clone()
    }

    /// The calls that set the mode alone, and those that set the gain
    /// alone.
    fn separate(&self) -> (Vec<bool>, Vec<i32>) {
        (
            self.modes.lock().unwrap().clone(),
            self.gains.lock().unwrap().clone(),
        )
    }
}

impl RecordingSource {
    fn gain_calls(&self) -> GainCalls {
        GainCalls {
            modes: std::sync::Arc::clone(&self.gain_modes),
            gains: std::sync::Arc::clone(&self.gains),
            profiles: std::sync::Arc::clone(&self.gain_profiles),
        }
    }

    fn check_restore(&self) -> Result<(), sdr_types::SourceError> {
        if self.fail_restore {
            return Err(sdr_types::SourceError::TuneRestoreFailed {
                tune: "tune failed: PLL unlocked".into(),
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
        if let Some(refusal) = &self.tune_refusal {
            return Err(sdr_types::SourceError::OutOfTunerRange(refusal.clone()));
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
            let cause = error.into();
            return Err(sdr_types::SourceError::SampleRate { cause });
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
    fn set_gain_profile(
        &mut self,
        manual: bool,
        gain_tenths: i32,
    ) -> Result<(), sdr_types::SourceError> {
        self.gain_profiles
            .lock()
            .unwrap()
            .push((manual, gain_tenths));
        self.gain_error.take().map_or(Ok(()), Err)
    }
    fn set_bias_tee(&mut self, enabled: bool) -> Result<(), sdr_types::SourceError> {
        self.bias.lock().unwrap().push(enabled);
        if let Some((state, cause)) = self.bias_error {
            return Err(sdr_types::SourceError::AntennaPower {
                state,
                cause: cause.into(),
            });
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

/// Source whose `set_converter_offset` always rejects — positive
/// proof the handler's state rollback runs on a live refusal.
/// A receiver that is playing, with nothing else set up.
fn playing() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source = Some(Box::new(RecordingSource::default()));
    state.running = true;
    (state, tx, rx)
}

/// Run one full block of silence through the controller.
fn read_block(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) {
    let fft = SharedFftBuffer::new(state.frontend.fft_size());
    state.source = Some(Box::new(RecordingSource {
        next_read: Some(Ok(ReadOutcome::from_count(state.bufs.iq.len()))),
        ..Default::default()
    }));
    process_iq_block(state, tx, &fft);
}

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
    fn set_gain_profile(
        &mut self,
        _manual: bool,
        _gain_tenths: i32,
    ) -> Result<(), sdr_types::SourceError> {
        Ok(())
    }
}

fn wefax_chart_in_progress() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.radio.set_mode(sdr_types::DemodMode::Wefax).unwrap();
    state.channel.bandwidth = state.radio.demod_config().default_bandwidth;
    state.source = Some(Box::new(RecordingSource::default()));
    state.running = true;
    state.center_freq = 4_235_000.0;
    wefax_decode_tap(&mut state, &tx, 0);
    drain(&rx);
    state.wefax.last_reported = Some(WefaxState::Imaging);
    let image = sdr_radio::wefax_image::WefaxImage::new().handle();
    image.write_line(0, 2, &[1, 2]);
    state.wefax.image = Some(image);
    (state, tx, rx)
}

fn assert_wefax_chart(state: &DspState, active: bool) {
    assert_eq!(state.wefax.decoder.is_some(), active);
    assert_eq!(state.wefax.presence.is_some(), active);
    assert_eq!(
        state.wefax.last_reported,
        active.then_some(WefaxState::Imaging)
    );
    assert_eq!(
        state.wefax.image.as_ref().unwrap().snapshot().is_some(),
        active
    );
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
        state.channel.vfo_offset = -850.0;
        state.wefax.last_reported = Some(WefaxState::Imaging);
        let image = sdr_radio::wefax_image::WefaxImage::new();
        state.wefax.image = Some(image.handle());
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
            assert!(state.wefax.handoff.is_none());
            assert_eq!(state.wefax.last_reported, Some(WefaxState::Imaging));
            assert!(image.handle().snapshot().is_some());
            assert!((state.center_freq - 4_235_000.0).abs() < f64::EPSILON);
            assert!((state.channel.vfo_offset + 850.0).abs() < f64::EPSILON);
        } else {
            assert!(matches!(
                events.as_slice(),
                [
                    DspToUi::VfoOffsetAdjusted(0.0),
                    DspToUi::SatelliteTuneResult(Ok(()))
                ]
            ));
            assert!(state.wefax.handoff.is_some());
            wefax_decode_tap(&mut state, &tx, 0);
            assert!(state.wefax.decoder.is_none());
            assert!(state.wefax.last_reported.is_none());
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
    assert!(state.wefax.handoff.is_some());
    handle_command(state, tx, UiToDsp::RestoreSatelliteTune(14_230_000.0));
    assert!(matches!(
        drain(rx).as_slice(),
        [DspToUi::SatelliteTuneRestored]
    ));
    assert!((state.center_freq - 14_230_000.0).abs() < f64::EPSILON);
    assert!(state.wefax.handoff.is_none());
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
        let mut old = LrptDecoder::new(live.clone(), state.lrpt.downlink).unwrap();
        old.assembler_mut().place_mcu(APID, 0, 0, &[[90_u8; 8]; 8]);
        state.lrpt.decoder = Some(old);
        state.lrpt.image = Some(live.clone());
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
            assert!(state.lrpt.decoder.is_none());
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
    state.scan.channels = vec![sdr_scanner::ScannerChannel {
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

pub(super) fn lrpt_scanner_channels(dwell_ms: u32) -> [sdr_scanner::ScannerChannel; 2] {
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
        let cmds = state.scan.scanner.handle_event(ScannerEvent::SampleTick {
            samples_consumed: ms * TEST_RATE_HZ / 1_000,
            sample_rate_hz: std::num::NonZeroU32::new(TEST_RATE_HZ).unwrap(),
        });
        apply_scanner_commands(state, &tx, cmds);
    };
    assert!(state.scan.retune_failed);
    assert!(state.transcription.owner.is_none());
    scanner::deliver_carrier(&mut state, &tx, true);
    tick(&mut state, SETTLE_MS);
    scanner::deliver_carrier(&mut state, &tx, true);
    assert_eq!(state.scan.scanner.state(), ScannerState::Dwelling);
    assert!(state.scan.muted);
    state.source = Some(Box::new(RecordingSource::default()));
    tick(&mut state, DWELL_MS);
    assert!(!state.scan.retune_failed);
    assert_eq!(
        state.transcription.owner.as_ref().unwrap().frequency_hz,
        channels[1].key.frequency_hz
    );
    assert_eq!(state.scan.scanner.state(), ScannerState::Retuning);
    scanner::deliver_carrier(&mut state, &tx, true);
    tick(&mut state, SETTLE_MS);
    assert_eq!(state.scan.scanner.state(), ScannerState::Listening);
    assert!(!state.scan.muted);
}
