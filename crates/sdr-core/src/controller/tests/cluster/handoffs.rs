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
            result: Err(_)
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
    assert!(rig.state.cluster.is_none());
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
