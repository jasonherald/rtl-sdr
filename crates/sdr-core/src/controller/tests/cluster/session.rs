use super::*;

#[test]
fn two_offsets_share_one_tune_and_only_confirmed_pcm_reaches_either_consumer() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    rig.command(UiToDsp::SetFftEnabled(false));
    rig.command(UiToDsp::SetVolume(0.5));
    rig.acquire(&out, Input::Upper, 1);
    rig.read(Input::Upper);
    let first = out.speech.try_recv().unwrap();
    assert_packet(&rig, &first, 1, 0.5);
    rig.command(UiToDsp::SetVolume(0.0));
    rig.read(Input::Upper);
    let muted = out.speech.try_recv().unwrap();
    assert_eq!(muted.samples.start, first.samples.end);
    assert_packet(&rig, &muted, 1, 0.0);

    // Wait past the short hang, discarding only the original channel's
    // filter tail. No further speech is allowed after ownership ends.
    for _ in 0..MAX_PROBE_READS {
        rig.read(Input::Quiet);
        for packet in out.speech.try_iter() {
            assert_eq!(packet.channel_index, 1);
        }
    }
    assert_eq!(
        out.events.try_iter().collect::<Vec<_>>(),
        [ClusterEvent::Owner(None)]
    );
    rig.command(UiToDsp::SetVolume(1.0));
    rig.acquire_fresh_lower(&out);
    rig.read(Input::Lower);
    assert_packet(&rig, &out.speech.try_recv().unwrap(), 0, 1.0);
    assert!(rig.tunes.try_recv().is_err());
    assert!(!rig.ui.try_iter().any(|event| matches!(
        event,
        DspToUi::ScannerActiveChannelChanged { .. } | DspToUi::VfoOffsetAdjusted(_)
    )));
}

#[test]
fn full_speech_queue_leaves_a_detectable_gap_without_stalling_the_speaker() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    rig.acquire(&out, Input::Upper, 1);
    for _ in 0..3 {
        rig.read(Input::Upper);
        assert!(rig.state.bufs.audio.iter().any(|s| s.l.abs() > PCM_FLOOR));
    }
    let first = out.speech.try_recv().unwrap();
    rig.read(Input::Upper);
    let next = out.speech.try_recv().unwrap();
    assert_eq!(next.samples.start - first.samples.end, 2 * READ_LEN as u64);
    assert_packet(&rig, &next, 1, 1.0);
    drop(out.speech);
    rig.read(Input::Upper);
    assert!(rig.state.bufs.audio.iter().any(|s| s.l.abs() > PCM_FLOOR));
    assert!(out.events.try_recv().is_err());
}

#[test]
fn stopping_and_restarting_preserves_the_manual_path_and_rechecks_the_signal() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    rig.acquire(&out, Input::Upper, 1);
    rig.command(UiToDsp::SetScannerEnabled(false));
    assert_eq!(
        out.events.try_iter().collect::<Vec<_>>(),
        [ClusterEvent::Owner(None), ClusterEvent::Stopped]
    );
    assert!(rig.state.scan.cluster.is_none() && rig.state.running);
    assert!(matches!(
        out.speech.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert!(rig.ui.try_iter().any(|event| matches!(
        event, DspToUi::ScannerStopped(tune)
        if (tune.center_hz - f64::from(CENTER)).abs() < f64::EPSILON
        && (tune.vfo_hz - MANUAL_OFFSET).abs() < f64::EPSILON
    )));
    let next = rig.start(false);
    rig.read(Input::Upper);
    assert!(next.events.try_recv().is_err());
    rig.acquire(&next, Input::Upper, 1);
    rig.read(Input::Upper);
    assert_packet(&rig, &next.speech.try_recv().unwrap(), 1, 1.0);
}

#[test]
fn disabled_squelch_only_dwells_on_a_continuous_carrier() {
    let mut rig = Rig::new(None);
    rig.state.radio.set_squelch_enabled(false);
    let out = rig.start(true);
    for _ in 0..MAX_PROBE_READS {
        rig.read(Input::Upper);
        assert!(rig.state.bufs.audio.iter().all(|s| *s == Stereo::default()));
    }
    assert_eq!(rig.state.bufs.audio.len(), AUDIO_READ_FRAMES);
    assert!(matches!(
        out.events.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert!(matches!(
        out.speech.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert!(rig.tunes.try_recv().is_err());
}

#[test]
fn stale_snapshot_unreachable_member_or_unverified_source_reject_before_tuning() {
    let mut rig = Rig::new(None);
    let mut rejected = vec![
        rig.request(|r| r.source_id = SourceSelectionId(6)),
        rig.request(|r| r.center_hz += 1),
        rig.request(|r| r.channels.push(bookmark(100_000))),
    ];
    rig.state.source_type = SourceType::RtlTcp;
    rejected.push(rig.request(|_| {}));
    rig.state.source_type = SourceType::Airspy;
    rig.state.sample_rate *= 2.0;
    rejected.push(rig.request(|_| {}));
    for out in rejected {
        out.assert_rejected();
    }
    assert!(rig.state.scan.cluster.is_none() && rig.state.running);
    assert!(rig.tunes.try_recv().is_err());
}

#[test]
fn hardware_rejection_does_not_announce_a_session_and_failed_rollback_stops_reception() {
    for (failure, running) in [
        (SourceError::TuneFailed("rejected".into()), true),
        (
            SourceError::TuneRestoreFailed {
                tune: "rejected".into(),
                restore: "lost".into(),
            },
            false,
        ),
    ] {
        let mut rig = Rig::new(Some(failure));
        let out = rig.request(|_| {});
        out.assert_rejected();
        assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
        assert!(rig.state.scan.cluster.is_none());
        assert_eq!(rig.state.running, running);
        assert_eq!(rig.state.source.is_some(), running);
    }
}

#[test]
fn source_loss_or_iq_gap_retires_the_owner_before_any_further_speech() {
    for input in [Input::Disconnected, Input::Gap] {
        let mut rig = Rig::new(None);
        let out = rig.start(false);
        rig.acquire(&out, Input::Upper, 1);
        rig.read(input);
        assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Owner(None)));
        if matches!(input, Input::Gap) {
            assert!(matches!(out.events.try_recv(), Ok(ClusterEvent::Failed(_))));
            assert!(rig.state.running);
        } else {
            assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Stopped));
            assert!(!rig.state.running);
        }
        assert!(rig.state.scan.cluster.is_none());
        assert!(matches!(
            out.speech.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }
}

#[test]
fn disconnected_owner_queue_blocks_later_audio_in_the_same_read() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    drop(out.events);
    // A single large input block can contain confirmation as well
    // as several intervals of speech for the newly selected channel.
    for _ in 0..MAX_PROBE_READS {
        rig.read(Input::Burst);
        if rig.state.scan.cluster.is_none() {
            break;
        }
    }
    assert!(rig.state.scan.cluster.is_none());
    assert!(matches!(
        out.speech.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn an_active_audio_tap_or_incompatible_filter_prevents_cluster_takeover() {
    let mut rig = Rig::new(None);
    let (tx, _audio) = mpsc::sync_channel(1);
    rig.command(UiToDsp::EnableAudioTap(tx));
    rig.request(|_| {}).assert_rejected();
    assert!(rig.state.audio_tap.tx.is_some());
    rig.command(UiToDsp::DisableAudioTap);
    rig.command(UiToDsp::SetFmIfNrEnabled(true));
    rig.request(|_| {}).assert_rejected();
    assert!(rig.tunes.try_recv().is_err());
}

#[test]
fn another_scan_request_cannot_take_over_but_a_gate_edit_ends_the_window() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    rig.request(|_| {}).assert_rejected();
    rig.acquire(&out, Input::Upper, 1);
    rig.command(UiToDsp::SetSquelchEnabled(false));
    assert_eq!(
        out.events.try_iter().collect::<Vec<_>>(),
        [ClusterEvent::Owner(None), ClusterEvent::Stopped]
    );
    assert!(rig.state.scan.cluster.is_none());
    assert!(!rig.state.radio.if_chain().squelch_enabled());
    assert!(rig.tunes.try_recv().is_err());
}
