//! Replay the original #1132 timing, including fractional frame boundaries.
use super::*;
use crate::messages::{RangeEventKind as Event, RangeRequest};
use sdr_scanner::range::RangeSettings;

#[test]
fn only_the_seventy_ms_call_opens_range_audio_at_local_capture_rates() {
    for (device, rate) in [
        (SourceType::Airspy, AIRSPY_RATE),
        (SourceType::RtlSdr, RTL_RATE),
    ] {
        for scene in [Scene::Short, Scene::Blip, Scene::Neighbor, Scene::Noise] {
            check(device, rate, scene);
        }
    }
}

fn check(device: SourceType, rate: f64, scene: Scene) {
    let (mut rig, cursor) = prepare_replay(rate, device, scene);
    let hz = |offset| u64::from(CENTER.strict_add_signed(offset));
    let mut settings = RangeSettings::new(hz(-STEP), hz(STEP));
    settings.spacing_hz = 25_000;
    let (req, events) = RangeRequest::new(
        rig.state.source_id,
        1,
        hz(0),
        settings.grid().unwrap(),
        std::collections::BTreeSet::new(),
    );
    rig.command(UiToDsp::StartRangeSearch(Box::new(req)));
    let mut heard = 0;
    while cursor.load(Ordering::Relaxed) < samples(rate, DURATION_MS) {
        assert!(rig.state.scanner_active(), "{device:?} {scene:?}");
        let before = cursor.load(Ordering::Relaxed);
        process_iq_block(&mut rig.state, &rig.tx, &rig.fft);
        assert!(cursor.load(Ordering::Relaxed) > before);
        heard += rig
            .state
            .audio_buf
            .iter()
            .filter(|s| s.l.abs() > PCM_FLOOR)
            .count();
    }
    rig.command(UiToDsp::RangeSearch(
        sdr_scanner::range::sweep::Command::Stop { session: 1 },
    ));
    let (mut starts, mut ends) = (0, 0);
    for event in events.try_iter() {
        match event.kind {
            Event::HitStarted(hit) => {
                assert_eq!(hit.target.frequency_hz, hz(STEP));
                starts += 1;
            }
            Event::HitEnded { .. } => ends += 1,
            Event::Failed(reason) | Event::Rejected(reason) => unreachable!("{reason}"),
            _ => (),
        }
    }
    if scene == Scene::Short {
        assert_eq!((starts, ends), (1, 1));
        assert!(heard >= 4 * AUDIO_READ_FRAMES, "{device:?} {heard}");
    } else {
        assert_eq!((starts, ends, heard), (0, 0, 0));
    }
}
