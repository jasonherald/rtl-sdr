use super::*;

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
        state.wefax.handoff = Some(WefaxHandoff::Tuned);
        handle_command(&mut state, &tx, UiToDsp::RestoreSatelliteTune(14_230_000.0));
        // A denial must be delivered even when the 500 ms status poll
        // is not yet due and the manager has already exited.
        state.rtl_tcp.poll_at = std::time::Instant::now() + RTL_TCP_STATE_POLL_INTERVAL;
        let fft = SharedFftBuffer::new(state.frontend.fft_size());
        process_iq_block(&mut state, &tx, &fft);
        poll_rtl_tcp_connection_state(&mut state, &tx);
        assert!(matches!(drain(&rx).as_slice(),
            [DspToUi::RtlTcpConnectionState(status)] if status == &denial));
        assert!(state.running && state.source.is_some());
        assert!(matches!(
            state.wefax.handoff,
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
    state.wefax.handoff = Some(WefaxHandoff::Tuned);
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
    assert!(!state.running && state.wefax.handoff.is_none() && state.source.is_none());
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
        assert!(state.acars.pre_lock.is_none() && state.orbcomm.pre_decim.is_none());
        assert!((state.center_freq - 137_900_000.0).abs() < f64::EPSILON);
    }
    assert_wefax_return(&mut state, &tx, &rx);
    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(true));
    assert!(state.acars.pre_lock.is_some());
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
        assert_eq!(state.recording.audio_writer.is_some(), !fail_read);
        assert_eq!(
            drain(&rx)
                .iter()
                .any(|event| matches!(event, DspToUi::AudioRecordingStarted(_))),
            !fail_read
        );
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
        let mut decoder = LrptDecoder::new(live.clone(), state.lrpt.downlink).unwrap();
        decoder
            .assembler_mut()
            .place_mcu(APID, 0, 0, &[[200_u8; 8]; 8]);
        state.lrpt.decoder = Some(decoder);
        state.lrpt.image = Some(live.clone());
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
        assert!(state.scan.scanner.is_enabled());
        handle_command(&mut state, &tx, UiToDsp::TrySatelliteTune(137_900_000.0));
        assert_eq!(state.scan.scanner.is_enabled(), reject_tune);
    }
}
