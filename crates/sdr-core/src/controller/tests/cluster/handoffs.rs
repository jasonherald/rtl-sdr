use super::*;
use crate::acars_airband_lock::AcarsEnableError;
use crate::messages::ScannerMutexReason;

fn assert_released(output: &Output) {
    assert_eq!(output.events.try_recv(), Ok(ClusterEvent::Owner(None)));
    assert_eq!(output.events.try_recv(), Ok(ClusterEvent::Stopped));
    assert!(matches!(
        output.speech.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn lockout_releases_owner_and_prevents_replaying_stale_snapshot() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    rig.acquire(&out, Input::Upper, 1);
    let key = bookmark(OFFSET).key;
    rig.command(UiToDsp::LockoutScannerChannel(key.clone()));
    assert_released(&out);
    rig.request(|_| {}).assert_rejected();
    assert!(rig.tunes.try_recv().is_err());

    rig.command(UiToDsp::UnlockScannerChannel(key));
    let out = rig.start(false);
    rig.acquire(&out, Input::Upper, 1);
}

#[test]
fn competing_decoders_cannot_take_cluster_but_satellite_pass_can() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    rig.acquire(&out, Input::Upper, 1);
    rig.command(UiToDsp::TryWefaxTune {
        id: 1,
        freq_hz: 6_338_600,
    });
    assert!(rig.ui.try_iter().any(|e| matches!(
        e,
        DspToUi::WefaxTuneResult {
            id: 1,
            result: Err(_),
            told: false,
        }
    )));
    rig.command(UiToDsp::SetAcarsEnabled(true));
    assert!(rig.ui.try_iter().any(|e| matches!(
        e,
        DspToUi::AcarsEnabledChanged(Err(AcarsEnableError::ScannerActive))
    )));
    rig.command(UiToDsp::SetOrbcommEnabled(true));
    assert!(
        rig.ui
            .try_iter()
            .any(|e| matches!(e, DspToUi::OrbcommEnabledChanged(false)))
    );
    assert!(rig.tunes.try_recv().is_err());
    assert!(out.events.try_recv().is_err());
    rig.read(Input::Upper);
    assert_eq!(out.speech.try_recv().unwrap().channel_index, 1);

    let pass = 137_900_000.0;
    rig.command(UiToDsp::TrySatelliteTune(pass));
    assert_eq!(rig.tunes.try_recv(), Ok(pass));
    assert!(
        rig.ui
            .try_iter()
            .any(|e| matches!(e, DspToUi::SatelliteTuneResult(Ok(()))))
    );
    assert_released(&out);
    assert!(rig.state.scan.cluster.is_none());
    assert!(rig.tunes.try_recv().is_err());
}

#[test]
fn only_successfully_opened_recordings_take_scan_ownership() {
    let dir = tempfile::tempdir().unwrap();
    for (start, stop) in [
        (
            UiToDsp::StartAudioRecording as fn(_) -> _,
            UiToDsp::StopAudioRecording,
        ),
        (
            UiToDsp::StartIqRecording as fn(_) -> _,
            UiToDsp::StopIqRecording,
        ),
    ] {
        let mut rig = Rig::new(None);
        let out = rig.start(false);
        rig.acquire(&out, Input::Upper, 1);
        rig.command(start(dir.path().join("missing/blocked.wav")));
        assert!(rig.ui.try_iter().any(|e| matches!(e, DspToUi::Error(_))));
        rig.read(Input::Upper);
        assert_eq!(out.speech.try_recv().unwrap().channel_index, 1);
        rig.command(start(dir.path().join("recording.wav")));
        assert_released(&out);
        assert!(rig.ui.try_iter().any(|e| matches!(
            e,
            DspToUi::ScannerMutexStopped(ScannerMutexReason::ScannerStoppedForRecording)
        )));
        rig.request(|_| {}).assert_rejected();
        assert!(rig.tunes.try_recv().is_err());
        rig.command(stop);
        let _restarted = rig.start(false);
    }
}

#[test]
fn missing_receiver_rejects_the_request_without_a_session() {
    let mut rig = Rig::new(None);
    rig.state.source = None;
    rig.request(|_| {}).assert_rejected();
    assert!(rig.state.scan.cluster.is_none());
    assert!(rig.tunes.try_recv().is_err());
}

#[test]
fn converter_display_center_can_exceed_the_hardware_integer_range() {
    const SHIFT: u64 = 1 << 32;
    let mut rig = Rig::new(None);
    let display = u64::from(CENTER) + SHIFT;
    rig.state.center_freq = display as f64;
    let output = rig.request(|r| {
        r.center_hz = display;
        for channel in &mut r.channels {
            channel.key.frequency_hz += SHIFT;
        }
    });
    assert!(matches!(
        output.events.try_recv(),
        Ok(ClusterEvent::Started { .. })
    ));
    assert_eq!(rig.tunes.try_recv(), Ok(display as f64));
    rig.acquire(&output, Input::Upper, 1);
}

#[test]
fn frontend_failure_releases_owner_and_resets_manual_audio_without_stopping_receiver() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    rig.acquire(&out, Input::Upper, 1);
    rig.read(Input::Upper);
    assert!(out.speech.try_recv().is_ok());

    // Exercise the actual frontend's BufferTooSmall error.
    rig.state.bufs.fft.clear();
    rig.read(Input::Upper);
    assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Owner(None)));
    assert!(matches!(out.events.try_recv(), Ok(ClusterEvent::Failed(_))));
    assert!(matches!(
        out.speech.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert!(rig.state.scan.cluster.is_none());
    assert_eq!(rig.state.bufs.audio, [] as [Stereo; 0]);
    assert!(rig.state.running && rig.state.source.is_some());
    assert_eq!(
        rig.state.channel.vfo_offset.to_bits(),
        MANUAL_OFFSET.to_bits()
    );
    assert!(rig.tunes.try_recv().is_err());
}

#[test]
fn rtl_without_a_post_tune_boundary_rejects_before_touching_the_receiver() {
    let mut rig = Rig::new(None);
    rig.state.source_type = SourceType::RtlSdr;
    let out = rig.request(|_| {});
    assert!(
        matches!(out.events.try_recv(), Ok(ClusterEvent::Rejected(reason)) if reason.contains("sequential"))
    );
    assert!(rig.tunes.try_recv().is_err());
    assert!(rig.state.scan.cluster.is_none() && rig.state.running);
}

#[test]
fn display_changes_keep_confirmed_audio_contiguous() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    rig.acquire(&out, Input::Upper, 1);
    rig.read(Input::Upper);
    let mut end = out.speech.try_recv().unwrap().samples.end;
    for cmd in [
        UiToDsp::SetFftSize(DEFAULT_FFT_SIZE * 2),
        UiToDsp::SetWindowFunction(FftWindow::Blackman),
        UiToDsp::SetFftSize(0),
    ] {
        rig.command(cmd);
        assert_eq!(rig.state.frontend.fft_size(), DEFAULT_FFT_SIZE * 2);
        rig.read(Input::Upper);
        let packet = out.speech.try_recv().unwrap();
        assert_eq!(packet.channel_index, 1);
        assert_eq!(packet.samples.start, end);
        end = packet.samples.end;
        assert!(out.events.try_recv().is_err());
    }
    assert!(rig.tunes.try_recv().is_err());
}
