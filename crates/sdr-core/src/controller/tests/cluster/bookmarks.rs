use super::*;
use crate::messages::ClusterStatus;
use sdr_transcription::TranscriptionInput::{ChannelChanged, Samples, SquelchOpened};

impl Rig {
    fn bookmarks(&mut self, channels: Vec<ScannerChannel>) {
        self.command(UiToDsp::UpdateScannerChannels(channels));
        self.command(UiToDsp::StartBookmarkCluster {
            source_id: self.state.source_id,
            priority_interruption: false,
        });
    }

    fn statuses(&self) -> Vec<ClusterStatus> {
        self.ui
            .try_iter()
            .filter_map(|event| match event {
                DspToUi::ClusterScanner(status) => Some(status),
                _ => None,
            })
            .collect()
    }

    fn confirm_call(&mut self, signal: Input, expected: i32) {
        let mut confirmed = false;
        for _ in 0..MAX_PROBE_READS {
            self.read(signal);
            if let Some(status) = self.statuses().first() {
                assert_eq!(
                    status,
                    &ClusterStatus::Owner(Some((bookmark(expected).key, BANDWIDTH)))
                );
                assert_eq!(
                    self.state
                        .transcript_owner
                        .as_ref()
                        .map(|owner| owner.frequency_hz),
                    Some(bookmark(expected).key.frequency_hz)
                );
                confirmed = true;
                break;
            }
        }
        assert!(confirmed, "no confirmed channel status arrived");
    }
}

#[test]
fn panel_uses_confirmed_nfm_ownership_for_pre_volume_asr_and_manual_return() {
    let mut rig = Rig::new(None);
    rig.state.radio.set_mode(DemodMode::Wfm).unwrap();
    let (tx, worker) = mpsc::sync_channel(128);
    rig.command(UiToDsp::EnableTranscription(tx));
    rig.bookmarks(vec![bookmark(-OFFSET), bookmark(OFFSET)]);
    assert!(
        matches!(rig.statuses().as_slice(), [ClusterStatus::Window {index:0,total:1,center_hz,dwell_only:false}] if *center_hz==u64::from(CENTER))
    );
    rig.command(UiToDsp::SetVolume(0.0));
    rig.confirm_call(Input::Upper, OFFSET);
    assert!(
        matches!(worker.try_recv(), Ok(ChannelChanged(Some(a))) if a.name==bookmark(OFFSET).key.name)
    );
    assert!(worker.try_recv().is_err());
    rig.read(Input::Upper);
    assert!(matches!(worker.try_recv(), Ok(SquelchOpened)));
    assert!(matches!(worker.try_recv(), Ok(Samples(pcm)) if pcm.iter().any(|s| s.abs()>PCM_FLOOR)));
    assert!(rig.state.audio_buf.iter().all(|s| *s == Stereo::default()));
    for _ in 0..MAX_PROBE_READS {
        rig.read(Input::Quiet);
    }
    assert_eq!(rig.statuses(), [ClusterStatus::Owner(None)]);
    assert!(
        worker
            .try_iter()
            .any(|ev| matches!(ev, ChannelChanged(None)))
    );
    rig.confirm_call(Input::Lower, -OFFSET);
    assert!(
        matches!(worker.try_recv(), Ok(ChannelChanged(Some(a))) if a.frequency_hz == bookmark(-OFFSET).key.frequency_hz)
    );
    rig.command(UiToDsp::SetScannerEnabled(false));
    assert!(matches!(worker.try_recv(), Ok(ChannelChanged(None))));
    assert_eq!(rig.state.radio.current_mode(), DemodMode::Wfm);
    assert_eq!(rig.tunes.try_iter().count(), 1);
    assert!(rig.state.transcript_owner.is_none());
}

#[test]
fn mid_call_attachment_and_backpressure_cannot_mix_visits() {
    let mut rig = Rig::new(None);
    rig.bookmarks(vec![bookmark(-OFFSET), bookmark(OFFSET)]);
    rig.statuses();
    rig.confirm_call(Input::Upper, OFFSET);
    let (tx, worker) = mpsc::sync_channel(2);
    rig.command(UiToDsp::EnableTranscription(tx));
    rig.read(Input::Upper);
    assert!(
        matches!(worker.try_recv(), Ok(ChannelChanged(Some(a))) if a.name == bookmark(OFFSET).key.name)
    );
    assert!(matches!(worker.try_recv(), Ok(SquelchOpened)));
    // Owner and edge consumed both slots. The next read must still
    // deliver PCM. Fill the queue again, this time in mid-sentence.
    for _ in 0..3 {
        rig.read(Input::Upper);
    }
    for _ in 0..2 {
        assert!(matches!(worker.try_recv(), Ok(Samples(_))));
    }
    // Split at the gap before resuming speech.
    rig.read(Input::Upper);
    assert!(matches!(worker.try_recv(), Ok(ChannelChanged(Some(_)))));
    assert!(matches!(worker.try_recv(), Ok(SquelchOpened)));
    rig.read(Input::Upper);
    assert!(matches!(worker.try_recv(), Ok(Samples(_))));
    rig.command(UiToDsp::DisableTranscription);
    assert!(rig.state.cluster.is_some());
    rig.command(UiToDsp::LockoutScannerChannel(bookmark(OFFSET).key));
    assert!(rig.state.scanner.is_locked_out(&bookmark(OFFSET).key));
    assert!(matches!(
        rig.statuses().as_slice(),
        [ClusterStatus::Owner(None), ClusterStatus::Window { .. }]
    ));
    rig.confirm_call(Input::Lower, -OFFSET);
    rig.command(UiToDsp::LockoutScannerChannel(bookmark(-OFFSET).key));
    assert!(rig.state.cluster.is_none());
    assert!(
        rig.ui
            .try_iter()
            .any(|event| matches!(event, DspToUi::ScannerEmptyRotation))
    );
}

#[test]
fn mixed_list_falls_back_as_a_whole_but_never_after_a_failed_tune() {
    let mut rig = Rig::live(|mut receiver| {
        receiver.allow_deferred = true;
        Box::new(receiver)
    });
    let mut other = bookmark(OFFSET);
    other.demod_mode = DemodMode::Am;
    rig.bookmarks(vec![bookmark(-OFFSET), other]);
    assert!(
        matches!(rig.statuses().as_slice(), [ClusterStatus::Sequential(reason)] if reason.contains("NFM"))
    );
    assert!(rig.state.scanner.is_enabled());
    assert_eq!(rig.state.scanner_channels.len(), 2);
    assert!(rig.state.cluster.is_none());

    let mut rig = Rig::new(Some(SourceError::TuneFailed("refused".into())));
    rig.bookmarks(vec![bookmark(OFFSET)]);
    assert!(matches!(
        rig.statuses().as_slice(),
        [ClusterStatus::Failed(_)]
    ));
    assert!(!rig.state.scanner_active());
    assert_eq!(rig.tunes.try_iter().count(), 1);
}

#[test]
fn stale_panel_source_and_capture_conflicts_leave_the_receiver_alone() {
    let mut rig = Rig::new(None);
    rig.command(UiToDsp::StartBookmarkCluster {
        source_id: SourceSelectionId(999),
        priority_interruption: true,
    });
    assert!(matches!(
        rig.statuses().as_slice(),
        [ClusterStatus::Failed(_)]
    ));
    rig.state.orbcomm_enabled = true;
    rig.bookmarks(vec![bookmark(OFFSET)]);
    assert!(matches!(
        rig.statuses().as_slice(),
        [ClusterStatus::Failed(_)]
    ));
    assert!(!rig.state.scanner_active());
    assert!(rig.tunes.try_recv().is_err());
}

#[test]
fn edits_replan_after_retiring_the_previous_owner_and_tag_frames_at_the_new_center() {
    let mut rig = Rig::new(None);
    rig.command(UiToDsp::SetFftSize(1024));
    rig.bookmarks(vec![bookmark(OFFSET)]);
    rig.statuses();
    rig.confirm_call(Input::Upper, OFFSET);
    rig.command(UiToDsp::SetSquelchEnabled(false));
    assert!(matches!(
        rig.statuses().as_slice(),
        [
            ClusterStatus::Owner(None),
            ClusterStatus::Window {
                dwell_only: true,
                ..
            }
        ]
    ));
    assert!(rig.state.transcript_owner.is_none());
    rig.command(UiToDsp::UpdateScannerChannels(vec![bookmark(4_000_000)]));
    let visits = rig.statuses();
    assert!(matches!(
        visits.as_slice(),
        [ClusterStatus::Window { total: 1, .. }]
    ));
    let center = rig.tunes.try_iter().last().unwrap();
    assert_ne!(center.to_bits(), f64::from(CENTER).to_bits());
    rig.read(Input::Quiet);
    assert!(rig.fft.take_frame_if_ready(|_, tag| {
        assert!(
            matches!(visits[0], ClusterStatus::Window { center_hz,.. } if Some(center_hz)==tag)
        );
        assert_eq!(tag, crate::controller::cluster::panel_center(&rig.state));
    }));
    rig.command(UiToDsp::SetScannerEnabled(false));
    rig.read(Input::Quiet);
    assert!(rig.fft.take_frame_if_ready(|_, tag| assert!(tag.is_none())));
    assert_eq!(rig.state.center_freq.to_bits(), f64::from(CENTER).to_bits());
}

#[test]
fn quiet_rotation_breaks_the_manual_transcript_even_without_a_confirmed_owner() {
    let mut rig = Rig::new(None);
    let (tx, worker) = mpsc::sync_channel(8);
    rig.command(UiToDsp::EnableTranscription(tx));
    rig.read(Input::Quiet);
    assert!(worker.try_iter().any(|ev| matches!(ev, Samples(_))));
    rig.bookmarks(vec![bookmark(OFFSET)]);
    assert!(matches!(worker.try_recv(), Ok(ChannelChanged(None))));
    rig.read(Input::Quiet);
    rig.command(UiToDsp::SetScannerEnabled(false));
    assert!(worker.try_recv().is_err());
}
