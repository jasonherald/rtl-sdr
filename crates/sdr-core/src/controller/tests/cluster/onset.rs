use super::*;

impl Rig {
    // The lower channel had several quiet looks. Verification must
    // remain private until all four fresh intervals have passed.
    pub(super) fn acquire_fresh_lower(&mut self, out: &Output) {
        let mut heard = false;
        for _ in 0..MAX_PROBE_READS {
            self.read(Input::Lower);
            if let Ok(event) = out.events.try_recv() {
                assert_eq!(event, ClusterEvent::Owner(Some(0)));
                let packet = out.speech.try_recv().expect("first verified interval");
                assert_eq!(packet.channel_index, 0);
                assert_eq!(packet.samples.end - packet.samples.start, READ_LEN as u64);
                assert_eq!(self.state.bufs.audio.len(), 4 * AUDIO_READ_FRAMES);
                assert_eq!(
                    &self.state.bufs.audio[..AUDIO_READ_FRAMES],
                    packet.audio.as_slice()
                );
                assert!(packet.audio.iter().any(|s| s.l.abs() > PCM_FLOOR));
                heard = true;
                break;
            }
            assert!(
                self.state
                    .bufs
                    .audio
                    .iter()
                    .all(|s| *s == Stereo::default())
            );
            assert!(out.speech.try_recv().is_err());
        }
        assert!(heard, "fresh call failed to confirm");
    }
}

#[test]
fn verified_pre_roll_is_in_order_and_matches_pre_volume_speech() {
    let mut rig = Rig::new(None);
    let (send, packets) = mpsc::sync_channel(8);
    let out = rig.request(|r| r.speech = Some(send));
    assert!(matches!(
        out.events.try_recv(),
        Ok(ClusterEvent::Started { .. })
    ));
    let capacity = rig.state.bufs.audio.capacity();
    rig.command(UiToDsp::SetVolume(0.5));
    for _ in 0..10 {
        rig.read(Input::Quiet);
    }
    for _ in 0..5 {
        rig.read(Input::Upper);
        assert!(packets.try_recv().is_err());
        assert!(out.events.try_recv().is_err());
        assert!(rig.state.bufs.audio.iter().all(|s| *s == Stereo::default()));
    }
    rig.read(Input::Upper);
    assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Owner(Some(1))));
    // The first complete FFT is 1,024 pairs. Subsequent looks land
    // one stride apart. Three quiet reads were lost to hardware settle.
    let mut next = 1_024 + (10 - 3 + 1) * READ_LEN as u64;
    for count in [4, 1] {
        if count == 1 {
            rig.read(Input::Upper);
        }
        assert_eq!(rig.state.bufs.audio.capacity(), capacity);
        assert_eq!(rig.state.bufs.audio.len(), count * AUDIO_READ_FRAMES);
        for chunk in rig.state.bufs.audio.as_chunks::<AUDIO_READ_FRAMES>().0 {
            let packet = packets.try_recv().expect("one packet per interval");
            assert_eq!(packet.channel_index, 1);
            assert_eq!(packet.samples, next..next + READ_LEN as u64);
            assert_eq!(packet.audio.len(), AUDIO_READ_FRAMES);
            assert!(packet.audio.iter().any(|s| s.l.abs() > PCM_FLOOR));
            for (speaker, raw) in chunk.iter().zip(&packet.audio) {
                assert_eq!(speaker.l.to_bits(), (raw.l * 0.25).to_bits());
                assert_eq!(speaker.r.to_bits(), (raw.r * 0.25).to_bits());
            }
            next = packet.samples.end;
        }
        assert!(packets.try_recv().is_err());
    }
}

#[test]
fn stopping_or_losing_iq_during_confirmation_discards_the_opening() {
    for gap in [false, true] {
        let mut rig = Rig::new(None);
        let out = rig.start(false);
        for _ in 0..10 {
            rig.read(Input::Quiet);
        }
        for _ in 0..5 {
            rig.read(Input::Upper);
        }
        if gap {
            rig.read(Input::Gap);
            assert!(matches!(out.events.try_recv(), Ok(ClusterEvent::Failed(_))));
        } else {
            rig.command(UiToDsp::SetScannerEnabled(false));
            assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Stopped));
        }
        assert!(rig.state.scan.cluster.is_none());
        assert!(out.events.try_recv().is_err());
        assert_eq!(out.speech.try_iter().count(), 0);
        let next = rig.start(false);
        for _ in 0..10 {
            rig.read(Input::Quiet);
            assert!(rig.state.bufs.audio.iter().all(|s| *s == Stereo::default()));
        }
        assert!(next.events.try_recv().is_err());
        assert!(next.speech.try_recv().is_err());
    }
}
