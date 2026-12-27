//! Simulated local hardware, including the actual frontend, selector and speaker.
use super::*;

const STEP: i32 = 1_000_000;
const SECOND: u32 = CENTER.strict_add_signed(STEP);
const FIRST_DWELL_READS: usize = 19; // 30 ms settle + 150 ms dwell, rounded to a detector frame
const SECOND_DWELL_READS: usize = 14; // 30 ms settle + 100 ms dwell, same cadence

fn receivers() -> impl Iterator<Item = Rig> {
    std::iter::once_with(|| Rig::new(None)).chain(std::iter::once_with(|| rtl::rig(None, false)))
}

fn two_windows(request: &mut ClusterWindowRequest) {
    // Deliberately interleave windows and reverse the higher pair.
    request.channels = vec![
        bookmark(STEP + OFFSET),
        bookmark(-OFFSET),
        bookmark(STEP - OFFSET),
        bookmark(OFFSET),
    ];
    request.channels[3].dwell_ms = 150;
}

fn visit(index: usize) -> ClusterEvent {
    ClusterEvent::Window {
        index,
        total: 2,
        center_hz: u64::from([CENTER, SECOND][index]),
    }
}

fn start(rig: &mut Rig) -> Output {
    let out = rig.dispatch(Some(0..=u64::MAX), two_windows);
    assert_eq!(
        out.events.try_recv(),
        Ok(ClusterEvent::Started {
            effective_rate_hz: f64::from(RATE),
            dwell_only: !rig.state.radio.if_chain().squelch_active(),
        })
    );
    assert_eq!(out.events.try_recv(), Ok(visit(0)));
    assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
    out
}

fn away(rig: &mut Rig) -> Output {
    let out = start(rig);
    for _ in 0..FIRST_DWELL_READS {
        rig.read(Input::Quiet);
    }
    assert_eq!(out.events.try_recv(), Ok(visit(1)));
    assert_eq!(rig.tunes.try_recv(), Ok(f64::from(SECOND)));
    assert_eq!(rig.state.center_freq.to_bits(), f64::from(SECOND).to_bits());
    out
}

fn assert_home(rig: &Rig) {
    assert_eq!(rig.state.center_freq.to_bits(), f64::from(CENTER).to_bits());
    assert_eq!(rig.state.vfo_offset.to_bits(), MANUAL_OFFSET.to_bits());
    assert!(rig.state.cluster.is_none());
    assert!(rig.tunes.try_recv().is_err());
}

#[test]
fn dwell_only_uses_longest_member_restarts_settling_and_wraps() {
    for mut rig in receivers() {
        rig.state.radio.set_squelch_enabled(false);
        let out = start(&mut rig);
        for (reads, index, hz) in [
            (FIRST_DWELL_READS, 1, SECOND),
            (SECOND_DWELL_READS, 0, CENTER),
            (FIRST_DWELL_READS, 1, SECOND),
        ] {
            for _ in 1..reads {
                rig.read(Input::Upper);
                assert!(rig.tunes.try_recv().is_err());
                assert!(out.events.try_recv().is_err());
                assert!(rig.state.audio_buf.iter().all(|s| *s == Stereo::default()));
            }
            rig.read(Input::Upper);
            assert_eq!(out.events.try_recv(), Ok(visit(index)));
            assert_eq!(rig.tunes.try_recv(), Ok(f64::from(hz)));
            assert!(out.speech.try_recv().is_err());
        }
        rig.command(UiToDsp::SetScannerEnabled(false));
        assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Stopped));
        assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
        assert_home(&rig);
    }
}

#[test]
fn confirmed_call_and_hang_hold_the_window_then_speech_uses_original_bookmark_indices() {
    for mut rig in receivers() {
        let out = start(&mut rig);
        rig.acquire(&out, Input::Upper, 3);
        let mut last = 0;
        for _ in 0..2 * FIRST_DWELL_READS {
            rig.read(Input::Upper);
            let packet = out.speech.try_recv().unwrap();
            assert_packet(&rig, &packet, 3, 1.0);
            last = packet.samples.end;
        }
        assert!(rig.tunes.try_recv().is_err());
        for i in 0..MAX_PROBE_READS {
            rig.read(Input::Quiet);
            for packet in out.speech.try_iter() {
                assert_eq!(packet.channel_index, 3);
                last = packet.samples.end;
            }
            if let Ok(event) = out.events.try_recv() {
                assert!(i >= HANG_MS as usize / 10);
                assert_eq!(event, ClusterEvent::Owner(None));
                break;
            }
        }
        assert_eq!(out.events.try_recv(), Ok(visit(1)));
        assert_eq!(rig.tunes.try_recv(), Ok(f64::from(SECOND)));
        for _ in 0..3 {
            rig.read(Input::Upper);
            assert_eq!(rig.state.audio_buf, [] as [Stereo; 0]);
        }
        rig.acquire(&out, Input::Lower, 2);
        rig.read(Input::Lower);
        let packet = out.speech.try_recv().unwrap();
        assert_packet(&rig, &packet, 2, 1.0);
        assert!(packet.samples.start > last);
        assert!(rig.tunes.try_recv().is_err());
    }
}

#[test]
fn invalid_later_window_or_changed_snapshot_rejects_everything_before_tuning() {
    use sdr_radio::af_chain::CtcssMode;
    let mut rig = Rig::new(None);
    rig.dispatch(Some(0..=u64::MAX), |r| {
        two_windows(r);
        r.channels[2].ctcss = Some(CtcssMode::Tone(999.0));
    })
    .assert_rejected();
    rig.dispatch(Some(0..=u64::from(CENTER)), two_windows)
        .assert_rejected();
    rig.dispatch(Some(0..=u64::MAX), |r| {
        two_windows(r);
        r.center_hz += 1;
    })
    .assert_rejected();
    rig.state.converter_offset_hz = f64::from(u32::MAX - CENTER);
    rig.dispatch(Some(0..=u64::MAX), two_windows)
        .assert_rejected();
    assert_home(&rig);
}

#[test]
fn rejected_next_window_is_never_advertised() {
    for (error, running) in [
        (SourceError::TuneFailed("rolled back".into()), true),
        (
            SourceError::TuneRestoreFailed {
                tune: "rejected".into(),
                restore: "lost".into(),
            },
            false,
        ),
    ] {
        let mut rig = Rig::new(None);
        let out = start(&mut rig);
        rig.reject.send(error).unwrap();
        for _ in 0..FIRST_DWELL_READS {
            rig.read(Input::Quiet);
        }
        assert_eq!(rig.tunes.try_recv(), Ok(f64::from(SECOND)));
        assert!(matches!(out.events.try_recv(), Ok(ClusterEvent::Failed(_))));
        assert_eq!(rig.state.running, running);
        assert_home(&rig);
    }
}

#[test]
fn failed_manual_restore_stops_playback_and_prevents_recording_the_wrong_window() {
    let dir = tempfile::tempdir().unwrap();
    for cmd in [
        UiToDsp::StartAudioRecording(dir.path().join("audio.wav")),
        UiToDsp::StartIqRecording(dir.path().join("iq.wav")),
    ] {
        let mut rig = Rig::new(None);
        let out = away(&mut rig);
        rig.reject
            .send(SourceError::TuneFailed("manual rejected".into()))
            .unwrap();
        rig.command(cmd);
        assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
        assert!(matches!(out.events.try_recv(), Ok(ClusterEvent::Failed(_))));
        assert!(!rig.state.running && rig.state.source.is_none());
        assert!(rig.state.iq_writer.is_none() && rig.state.audio_writer.is_none());
        assert!(!rig.ui.try_iter().any(|event| matches!(
            event,
            DspToUi::IqRecordingStarted(_) | DspToUi::AudioRecordingStarted(_)
        )));
        assert_home(&rig);
    }
}

#[test]
fn gap_or_bookmark_change_ends_the_visit_and_restores_manual_tuning() {
    for gap in [false, true] {
        let mut rig = rtl::rig(None, false);
        let out = away(&mut rig);
        rig.acquire(&out, Input::Upper, 0);
        if gap {
            rig.read(Input::Gap);
        } else {
            rig.command(UiToDsp::UpdateScannerChannels(vec![bookmark(OFFSET)]));
        }
        assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Owner(None)));
        let event = out.events.try_recv().unwrap();
        if gap {
            assert!(matches!(event, ClusterEvent::Failed(_)));
        } else {
            assert_eq!(event, ClusterEvent::Stopped);
        }
        assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
        assert!(rig.state.running);
        assert_home(&rig);
    }
}

#[test]
fn satellite_takeover_or_source_stop_never_issues_an_extra_tune() {
    for satellite in [true, false] {
        let mut rig = rtl::rig(None, false);
        let out = away(&mut rig);
        if satellite {
            let pass = 137_900_000.0_f64;
            rig.command(UiToDsp::TrySatelliteTune(pass));
            assert_eq!(rig.tunes.try_recv(), Ok(pass));
            assert_eq!(rig.state.center_freq.to_bits(), pass.to_bits());
            assert_eq!(rig.state.vfo_offset.to_bits(), 0.0_f64.to_bits());
        } else {
            rig.command(UiToDsp::Stop);
            assert!(!rig.state.running);
            assert_home(&rig);
        }
        assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Stopped));
        assert!(rig.tunes.try_recv().is_err());
    }
}

#[test]
fn failed_satellite_handoff_after_an_airspy_restart_releases_audio_and_returns_home() {
    let mut rig = Rig::new(None);
    let out = away(&mut rig);
    rig.acquire(&out, Input::Upper, 0);
    let pass = 137_900_000.0;
    rig.reject
        .send(SourceError::TuneFailed("rolled back".into()))
        .unwrap();
    rig.command(UiToDsp::TrySatelliteTune(pass));
    assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Owner(None)));
    assert!(matches!(out.events.try_recv(), Ok(ClusterEvent::Failed(_))));
    assert_eq!(rig.tunes.try_recv(), Ok(pass));
    assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
    assert!(
        rig.ui
            .try_iter()
            .any(|e| matches!(e, DspToUi::SatelliteTuneResult(Err(_))))
    );
    assert!(rig.state.running && rig.state.wefax_handoff.is_none());
    assert_home(&rig);
}

#[test]
fn dropped_subscriber_never_strands_the_receiver_on_a_different_center() {
    let mut rig = Rig::new(None);
    let abandoned = rig.dispatch(Some(0..=u64::MAX), |r| {
        r.channels = vec![bookmark(STEP - OFFSET), bookmark(STEP + OFFSET)];
        let (tx, rx) = mpsc::channel();
        drop(rx);
        r.events = tx;
    });
    assert!(matches!(
        abandoned.events.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert_eq!(rig.tunes.try_recv(), Ok(f64::from(SECOND)));
    assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
    assert_home(&rig);
}

#[test]
fn lockout_in_another_window_invalidates_the_whole_snapshot_until_unlocked() {
    let mut rig = Rig::new(None);
    let out = away(&mut rig);
    let key = bookmark(OFFSET).key;
    rig.command(UiToDsp::LockoutScannerChannel(key.clone()));
    assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Stopped));
    assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
    rig.dispatch(Some(0..=u64::MAX), two_windows)
        .assert_rejected();
    assert_home(&rig);
    rig.command(UiToDsp::UnlockScannerChannel(key));
    let _restarted = start(&mut rig);
}

#[test]
fn rejected_hop_away_from_home_restores_the_manual_tune_without_a_phantom_visit() {
    let mut rig = Rig::new(None);
    let out = rig.dispatch(Some(0..=u64::MAX), |r| {
        two_windows(r);
        r.channels
            .extend([bookmark(2 * STEP - OFFSET), bookmark(2 * STEP + OFFSET)]);
    });
    assert!(matches!(
        out.events.try_recv(),
        Ok(ClusterEvent::Started { .. })
    ));
    assert!(matches!(
        out.events.try_recv(),
        Ok(ClusterEvent::Window { index: 0, .. })
    ));
    assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
    for _ in 0..FIRST_DWELL_READS {
        rig.read(Input::Quiet);
    }
    assert!(matches!(
        out.events.try_recv(),
        Ok(ClusterEvent::Window { index: 1, .. })
    ));
    assert_eq!(rig.tunes.try_recv(), Ok(f64::from(SECOND)));
    rig.reject
        .send(SourceError::TuneFailed("rolled back".into()))
        .unwrap();
    for _ in 0..SECOND_DWELL_READS {
        rig.read(Input::Quiet);
    }
    assert!(matches!(out.events.try_recv(), Ok(ClusterEvent::Failed(_))));
    assert_eq!(
        rig.tunes.try_recv(),
        Ok(f64::from(SECOND.strict_add_signed(STEP)))
    );
    assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
    assert!(rig.state.running);
    assert_home(&rig);
}
