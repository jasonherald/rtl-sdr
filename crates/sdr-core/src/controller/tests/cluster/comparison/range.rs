//! Range Search shares the bookmark replay clock, PCM threshold and owner checks.
use super::*;
use crate::messages::{RangeEventKind as Event, RangeEvents, RangeRequest};
use sdr_scanner::range::windows::RangePlan;
use sdr_scanner::range::{RangeSettings, sweep::Command};
use std::collections::BTreeSet;

mod sweep;

const LOW_HZ: u64 = 150_000_000;
const HIGH_HZ: u64 = 160_000_000;
const SPACING_HZ: u32 = STEP as u32;
const SPARSE_HZ: u32 = 2 * SPACING_HZ;
const SHORT_ONSETS_MS: &[usize] = &[ONSET_MS, 83, 87, 91];

pub(super) fn plan(rig: &mut Rig, settings: RangeSettings, locked: &BTreeSet<u64>) -> RangePlan {
    let (tx, rx) = mpsc::sync_channel(1);
    rig.command(UiToDsp::InspectRange(tx));
    let receiver = rx.try_recv().unwrap().unwrap();
    assert_eq!(receiver.unavailable, None);
    receiver
        .plan(settings.grid().unwrap(), locked)
        .unwrap()
        .plan
}

pub(super) fn example() -> RangeSettings {
    RangeSettings::new(LOW_HZ, HIGH_HZ)
}

pub(super) fn start(
    rig: &mut Rig,
    session: u64,
    settings: RangeSettings,
    locked: BTreeSet<u64>,
) -> RangeEvents {
    let (req, events) = RangeRequest::new(
        rig.state.source_id,
        session,
        rig.state.center_freq as u64,
        settings.grid().unwrap(),
        locked,
    );
    rig.command(UiToDsp::StartRangeSearch(Box::new(req)));
    assert!(rig.state.scanner_active(), "{:?}", events.try_recv());
    events
}

pub(super) fn stop(rig: &mut Rig, session: u64) {
    rig.command(UiToDsp::RangeSearch(Command::Stop { session }));
    assert!(!rig.state.scanner_active());
    assert!(rig.state.transcription.owner.is_none());
}

pub(super) fn start_pair(rig: &mut Rig) -> RangeEvents {
    let hz = |offset| u64::from(CENTER.strict_add_signed(offset));
    let mut settings = RangeSettings::new(hz(-STEP), hz(STEP));
    settings.spacing_hz = SPARSE_HZ;
    start(rig, 1, settings, BTreeSet::new())
}

pub(super) fn finish_pair(rig: &mut Rig, events: &RangeEvents, heard: Option<u64>) {
    stop(rig, 1);
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    for event in events.try_iter() {
        match event.kind {
            Event::HitStarted(hit) => {
                assert_eq!(hit.transcript.frequency_hz, hit.target.frequency_hz);
                starts.push(hit.target);
            }
            Event::HitEnded { target, .. } => ends.push(target),
            Event::Failed(reason) | Event::Rejected(reason) => unreachable!("{reason}"),
            _ => (),
        }
    }
    assert_eq!(starts, ends);
    assert!(
        starts.iter().map(|target| target.frequency_hz).eq(heard),
        "{starts:?} vs {heard:?}"
    );
}

fn check_range(m: &Measurement, scene: Scene, rate: f64) {
    let expected = match scene {
        Scene::Short | Scene::Call => Some(STEP),
        Scene::Overlap => Some(-STEP),
        _ => None,
    };
    assert_eq!(m.tunes, 1);
    assert_eq!(
        m.first.map(|(_, owner)| owner),
        expected.map(|hz| bookmark(hz).key.frequency_hz),
        "{scene:?} {rate}"
    );
    if scene == Scene::Short {
        assert!(m.active_frames >= MIN_SHORT_FRAMES, "{rate} {m:?}");
    }
}

const CONTROLS: [Scene; 6] = [
    Scene::Blip,
    Scene::Neighbor,
    Scene::Noise,
    Scene::Weak,
    Scene::Dc,
    Scene::Between,
];

#[test]
fn only_the_seventy_ms_call_opens_range_audio_at_local_capture_rates() {
    for (device, rate) in [
        (SourceType::Airspy, AIRSPY_RATE),
        (SourceType::RtlSdr, RTL_RATE),
    ] {
        for scene in [Scene::Short].into_iter().chain(CONTROLS) {
            let m = run(rate, device, Mode::Range, scene);
            check_range(&m, scene, rate);
        }
    }
}

pub(super) fn profiles() -> impl Iterator<Item = (SourceType, f64)> {
    [
        (SourceType::RtlSdr, sdr_source_rtlsdr::SAMPLE_RATES),
        (SourceType::Airspy, sdr_source_airspy::DEFAULT_SAMPLE_RATES),
    ]
    .into_iter()
    .flat_map(|(device, rates)| rates.iter().map(move |&rate| (device, rate)))
}

fn report(
    device: SourceType,
    rate: f64,
    mode: Mode,
    scene: Scene,
    onset: usize,
    visible: bool,
) -> Measurement {
    let m = trial(rate, device, mode, scene, onset, visible);
    let ms = 1000.0 * m.pairs as f64 / rate;
    let cpu = cpu_percent(m.cpu, ms);
    let speed = ms / m.wall.as_secs_f64() / 1000.0;
    let latency = m.first.map_or_else(
        || "none,".into(),
        |(at, owner)| format!("{:.3},{owner}", at as f64 * 1000.0 / rate - onset as f64),
    );
    eprintln!(
        "timing,{device:?},{rate},{mode:?},{scene:?},{onset},{visible},{},{cpu},{speed:.2},{latency},{}",
        m.tunes, m.active_frames
    );
    if mode == Mode::Range {
        check_range(&m, scene, rate);
    } else {
        check(&m, rate, mode, scene);
    }
    m
}

#[test]
#[ignore = "release timing across receiver profiles, onsets and display states"]
fn range_timing_matrix() {
    for (device, rate) in profiles() {
        for scene in [Scene::Call, Scene::Overlap, Scene::Short]
            .into_iter()
            .chain(CONTROLS)
        {
            let onsets: &[usize] = match scene {
                Scene::Short | Scene::Blip => SHORT_ONSETS_MS,
                _ => &[ONSET_MS],
            };
            for &onset in onsets {
                let off = report(device, rate, Mode::Range, scene, onset, false);
                let on = report(device, rate, Mode::Range, scene, onset, true);
                assert_eq!((off.first, off.active_frames), (on.first, on.active_frames));
                report(device, rate, Mode::Cluster, scene, onset, false);
                // A receiver DC spur follows a Sequential retune onto the
                // selected channel. It isn't the same off-channel control.
                if scene != Scene::Dc {
                    report(device, rate, Mode::Sequential, scene, onset, false);
                }
            }
        }
    }
}
