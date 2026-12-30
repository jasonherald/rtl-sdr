//! RTL-SDR has no lost-pair counters. Only the read segment is meaningful.
use super::*;

struct RtlReceiver {
    inner: LocalReceiver,
    segment: Option<u64>,
    fresh_tunes_left: usize,
    handoff_error: Option<SourceError>,
}

impl Source for RtlReceiver {
    fn name(&self) -> &'static str {
        "simulated RTL-SDR"
    }
    fn start(&mut self) -> Result<(), SourceError> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), SourceError> {
        Ok(())
    }
    fn tune(&mut self, _: f64) -> Result<(), SourceError> {
        unreachable!("an ordinary tune cannot establish an RTL-SDR boundary")
    }
    fn tune_fresh(&mut self, hz: f64) -> Result<(), SourceError> {
        self.inner.tune_now(hz)?;
        if hz.to_bits() == PASS.to_bits()
            && let Some(error) = self.handoff_error.take()
        {
            self.segment = match error {
                SourceError::TuneFailed(_) => self.segment.map(|id| id + 1),
                _ => None,
            };
            return Err(error);
        }
        if self.fresh_tunes_left > 0 {
            self.fresh_tunes_left -= 1;
            self.inner.input.try_iter().for_each(drop);
            self.segment = self.segment.map(|id| id + 1);
        }
        Ok(())
    }
    fn read_segment(&self) -> Option<u64> {
        self.segment
    }
    fn tuner_bands(&self) -> &[std::ops::RangeInclusive<u32>] {
        self.inner.tuner_bands()
    }
    fn sample_rates(&self) -> &[f64] {
        self.inner.sample_rates()
    }
    fn sample_rate(&self) -> f64 {
        self.inner.sample_rate()
    }
    fn set_sample_rate(&mut self, _: f64) -> Result<(), SourceError> {
        unreachable!("an in-window scan must preserve the capture rate")
    }
    fn read_samples(
        &mut self,
        output: &mut [Complex],
        max_wait: std::time::Duration,
    ) -> Result<ReadOutcome, SourceError> {
        let before = self.inner.loss.read;
        let n = self.inner.read_samples(output, max_wait)?;
        if self.inner.loss.read != before {
            self.segment = self.segment.map(|id| id + 1);
        }
        Ok(n)
    }
    fn set_gain_profile(&mut self, _manual: bool, _gain_tenths: i32) -> Result<(), SourceError> {
        Ok(())
    }
}

pub(super) fn rig(failure: Option<SourceError>, stale: bool) -> Rig {
    with_handoff(failure, if stale { 0 } else { usize::MAX }, None)
}

const PASS: f64 = 137_900_000.0;

pub(super) fn with_handoff(
    failure: Option<SourceError>,
    fresh_tunes_left: usize,
    handoff_error: Option<SourceError>,
) -> Rig {
    let mut rig = Rig::with_receiver(failure, |inner| {
        Box::new(RtlReceiver {
            inner,
            segment: Some(7),
            fresh_tunes_left,
            handoff_error,
        })
    });
    rig.state.source_type = SourceType::RtlSdr;
    rig
}

#[test]
fn rtl_discards_a_backlog_then_releases_the_owner_before_post_gap_audio() {
    let mut rig = rig(None, false);
    for _ in 0..MAX_PROBE_READS {
        rig.input.send(Input::Upper).unwrap();
    }
    let out = rig.start(false);
    for _ in 0..MAX_PROBE_READS {
        rig.read(Input::Quiet);
    }
    assert!(out.events.try_recv().is_err());
    assert!(out.speech.try_recv().is_err());
    rig.acquire_fresh_lower(&out);
    rig.read(Input::Lower);
    assert_packet(&rig, &out.speech.try_recv().unwrap(), 0, 1.0);
    rig.read(Input::Gap);
    assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Owner(None)));
    assert!(matches!(out.events.try_recv(), Ok(ClusterEvent::Failed(_))));
    assert!(matches!(
        out.speech.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert!(rig.state.running && rig.state.scan.cluster.is_none());
    assert_eq!(rig.state.bufs.audio, [] as [Stereo; 0]);
    assert!(rig.tunes.try_recv().is_err());
    let next = rig.start(false);
    rig.acquire(&next, Input::Upper, 1);
}

#[test]
fn rtl_requires_a_new_segment_even_at_the_same_center() {
    let mut rig = rig(None, true);
    rig.request(|_| {}).assert_rejected();
    assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
    assert!(rig.state.scan.cluster.is_none() && rig.state.running);
}

fn unplugged() -> SourceError {
    SourceError::Disconnected {
        cause: "device lost".into(),
    }
}

/// The dead reader is found by a tune, and the stop of an RTL-SDR has
/// nothing left to send. The tune's error is the only sign.
#[test]
fn rtl_unplugged_at_a_scan_tune_tells_the_user_once() {
    let lost = [(false, "The connection to the RTL-SDR was lost.".to_owned())];
    let mut rig = with_handoff(None, usize::MAX, Some(unplugged()));
    let out = rig.start(false);
    rig.acquire(&out, Input::Upper, 1);
    rig.ui.try_iter().for_each(drop);
    rig.command(UiToDsp::TrySatelliteTune(PASS));
    assert_eq!(rig.texts(), lost);

    let mut rig = self::rig(Some(unplugged()), false);
    rig.request(|_| {}).assert_rejected();
    assert_eq!(rig.texts(), lost);
}

#[test]
fn rtl_recovery_preserves_playback_but_failed_reader_restart_stops_it() {
    for (error, running) in [
        (SourceError::TuneFailed("restored".into()), true),
        (
            SourceError::ReadFailed("endpoint reset failed".into()),
            false,
        ),
        (unplugged(), false),
    ] {
        let mut rig = rig(Some(error), false);
        rig.request(|_| {}).assert_rejected();
        assert!(rig.state.scan.cluster.is_none());
        assert_eq!(rig.state.running, running);
        assert_eq!(rig.state.source.is_some(), running);
    }
}

fn assert_satellite_reply(rig: &Rig, expected_error: Option<String>, running: bool) {
    let reply = rig
        .ui
        .try_iter()
        .find_map(|event| match event {
            DspToUi::SatelliteTuneResult(result) => Some(result),
            _ => None,
        })
        .expect("satellite handoff response");
    if let Some(expected) = expected_error {
        let error = reply.unwrap_err();
        assert_eq!(error.stops_playback(), !running);
        assert!(
            matches!(error, crate::messages::SatelliteTuneError::Source(e)
            if e.to_string() == expected)
        );
    } else {
        reply.unwrap();
    }
}

#[test]
fn rtl_satellite_handoff_releases_the_call_even_after_a_successful_rollback() {
    for (failure, running) in [
        (None, true),
        (Some(SourceError::TuneFailed("restored".into())), true),
        (Some(SourceError::ReadFailed("USB reset".into())), false),
        (Some(unplugged()), false),
    ] {
        let accepted = failure.is_none();
        let expected = failure.as_ref().map(ToString::to_string);
        let mut rig = with_handoff(None, usize::MAX, failure);
        let out = rig.start(false);
        rig.acquire(&out, Input::Upper, 1);
        rig.read(Input::Upper);
        assert_packet(&rig, &out.speech.try_recv().unwrap(), 1, 1.0);
        rig.command(UiToDsp::TrySatelliteTune(PASS));
        assert_eq!(rig.tunes.try_recv(), Ok(PASS));
        assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Owner(None)));
        if accepted {
            assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Stopped));
        } else {
            assert!(matches!(out.events.try_recv(), Ok(ClusterEvent::Failed(_))));
        }
        assert!(rig.state.scan.cluster.is_none());
        assert_eq!(rig.state.running, running);
        assert_eq!(rig.state.wefax.handoff.is_some(), accepted);
        assert!(matches!(
            out.speech.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert_eq!(rig.state.bufs.audio, [] as [Stereo; 0]);
        assert_satellite_reply(&rig, expected, running);
    }
}

#[test]
fn competing_rtl_starts_cannot_replace_or_interrupt_a_confirmed_call() {
    let mut rig = rig(None, false);
    let active = rig.start(false);
    rig.acquire(&active, Input::Upper, 1);
    rig.read(Input::Upper);
    let mut end = active.speech.try_recv().unwrap().samples.end;
    let segment = rig.state.source.as_ref().unwrap().read_segment();

    for disconnected in [false, true] {
        let other = rig.request(|request| {
            if disconnected {
                let (tx, rx) = mpsc::channel();
                drop(rx);
                request.events = tx;
            }
        });
        if disconnected {
            assert!(matches!(
                other.events.try_recv(),
                Err(mpsc::TryRecvError::Disconnected)
            ));
        } else {
            other.assert_rejected();
        }
        assert!(rig.tunes.try_recv().is_err());
        assert_eq!(rig.state.source.as_ref().unwrap().read_segment(), segment);
        rig.read(Input::Upper);
        let packet = active.speech.try_recv().unwrap();
        assert_packet(&rig, &packet, 1, 1.0);
        assert_eq!(packet.samples.start, end);
        end = packet.samples.end;
        assert!(matches!(
            active.events.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }
    rig.command(UiToDsp::SetScannerEnabled(false));
    assert_eq!(active.events.try_recv(), Ok(ClusterEvent::Owner(None)));
    assert_eq!(active.events.try_recv(), Ok(ClusterEvent::Stopped));
}
