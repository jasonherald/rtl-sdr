//! Live controller with simulated, acknowledged local sources.
use super::*;
use crate::messages::{RangeEventKind as Event, RangeEvents, RangeHit, RangeRequest};
use sdr_scanner::range::{
    Direction, RangeSettings,
    sweep::{Command, Phase},
};
use sdr_transcription::TranscriptionInput::{ChannelChanged, Samples, SquelchOpened};

mod audio;
mod continuity;
mod lifecycle;
mod refused_lines;
mod tones;

const HOME: u64 = CENTER as u64;
pub(super) const LOWER: u64 = HOME - 25_000;
pub(super) const UPPER: u64 = HOME + 25_000;

pub(super) fn pair() -> RangeSettings {
    RangeSettings {
        spacing_hz: 50_000,
        hang_ms: 500,
        dwell_ms: 100,
        ..RangeSettings::new(LOWER, UPPER)
    }
}

pub(super) fn wide() -> RangeSettings {
    RangeSettings {
        upper_hz: LOWER + 1_000_000,
        spacing_hz: 1_000_000,
        ..pair()
    }
}

/// Outside the capture, so that the search leaves the manual center.
pub(super) fn far() -> RangeSettings {
    const AWAY_HZ: u64 = 4_000_000;
    RangeSettings {
        lower_hz: LOWER + AWAY_HZ,
        upper_hz: UPPER + AWAY_HZ,
        ..pair()
    }
}

fn receivers() -> impl Iterator<Item = Rig> {
    std::iter::once_with(|| Rig::new(None)).chain(std::iter::once_with(|| rtl::rig(None, false)))
}

pub(super) fn request(session: u64, settings: RangeSettings) -> (RangeRequest, RangeEvents) {
    RangeRequest::new(
        SourceSelectionId(7),
        session,
        HOME,
        settings.grid().unwrap(),
        std::collections::BTreeSet::new(),
    )
}

pub(super) fn begin(rig: &mut Rig, session: u64, settings: RangeSettings) -> RangeEvents {
    let (req, events) = request(session, settings);
    rig.command(UiToDsp::StartRangeSearch(Box::new(req)));
    events
}

pub(super) fn start(rig: &mut Rig, settings: RangeSettings) -> RangeEvents {
    let events = begin(rig, 1, settings);
    let event = events.try_recv().unwrap();
    assert_eq!(event.source_id, rig.state.source_id);
    assert_eq!(event.visit.session, 1);
    assert_eq!(event.visit.serial, 0);
    assert!(matches!(event.kind, Event::Window { .. }), "{event:?}");
    events
}

pub(super) fn stop(rig: &mut Rig, session: u64) {
    rig.command(UiToDsp::RangeSearch(Command::Stop { session }));
}

fn read(rig: &mut Rig, n: usize, input: Input) {
    for _ in 0..n {
        rig.read(input);
    }
}

fn hits(events: &RangeEvents) -> Vec<RangeHit> {
    events
        .try_iter()
        .filter_map(|e| match e.kind {
            Event::HitStarted(h) => Some(h),
            Event::Failed(reason) | Event::Rejected(reason) => unreachable!("{reason}"),
            _ => None,
        })
        .collect()
}

fn acquire(rig: &mut Rig, events: &RangeEvents, input: Input) -> RangeHit {
    read(rig, MAX_PROBE_READS, input);
    let mut calls = hits(events);
    assert_eq!(calls.len(), 1);
    calls.pop().unwrap()
}

#[test]
fn one_window_discards_old_iq_and_wraps_without_rewriting_the_tuner() {
    for mut rig in receivers() {
        assert!(rig.state.scan.channels.is_empty());
        for _ in 0..50 {
            rig.input.send(Input::Upper).unwrap();
        }
        let events = start(&mut rig, pair());
        read(&mut rig, 200, Input::Quiet);
        assert!(hits(&events).is_empty());
        assert_eq!(
            acquire(&mut rig, &events, Input::Lower).target.frequency_hz,
            LOWER
        );
        stop(&mut rig, 1);
        assert_eq!(
            rig.tunes.try_iter().collect::<Vec<_>>(),
            [f64::from(CENTER)]
        );
        assert_eq!(
            rig.state.channel.vfo_offset.to_bits(),
            MANUAL_OFFSET.to_bits()
        );
        assert!(matches!(
            events.try_recv().unwrap().kind,
            Event::HitEnded { .. }
        ));
        assert!(matches!(events.try_recv().unwrap().kind, Event::Stopped));
        assert!(events.try_recv().is_err());
    }
}

#[test]
fn only_confirmed_visits_are_advertised_and_failed_hops_return_home() {
    for mut rig in receivers() {
        let events = start(&mut rig, wide());
        assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
        read(&mut rig, 15, Input::Quiet);
        let second = rig.tunes.try_recv().expect("second window");
        assert!(second > f64::from(CENTER));
        assert!(events.try_iter().any(|e| e.visit.serial == 1
            && e.visit.window == 1
            && matches!(e.kind, Event::Window { total: 2, .. })));
        rig.reject
            .send(SourceError::TuneFailed("no lock".into()))
            .unwrap();
        read(&mut rig, 14, Input::Quiet);
        assert!(rig.state.scan.cluster.is_none());
        assert!(rig.state.running);
        assert_eq!(
            rig.tunes.try_iter().collect::<Vec<_>>(),
            [f64::from(CENTER); 2]
        );
        let events: Vec<_> = events.try_iter().map(|e| e.kind).collect();
        assert!(matches!(events.last(), Some(Event::Failed(_))));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::Window { .. } | Event::HitStarted(_)))
        );
    }
}

#[test]
fn delayed_commands_cannot_resume_a_retired_visit_or_stop_a_new_search() {
    let mut rig = Rig::new(None);
    let old = start(&mut rig, pair());
    let call = acquire(&mut rig, &old, Input::Upper);
    stop(&mut rig, 1);
    let new = begin(&mut rig, 2, pair());
    let next = acquire(&mut rig, &new, Input::Upper);
    assert_ne!(next.target, call.target);
    rig.command(UiToDsp::RangeSearch(Command::Lockout(call.target)));
    stop(&mut rig, 1);
    assert!(new.try_recv().is_err());
    assert!(rig.state.scanner_active());
    stop(&mut rig, 2);
    assert!(matches!(
        begin(&mut rig, 2, pair()).try_recv().unwrap().kind,
        Event::Rejected(_)
    ));
    assert_eq!(rig.tunes.try_iter().count(), 2);
}

#[test]
fn silent_hold_retires_once_and_a_new_call_gets_its_own_marker() {
    let mut rig = Rig::new(None);
    let events = start(&mut rig, pair());
    let hit = acquire(&mut rig, &events, Input::Upper);
    rig.command(UiToDsp::RangeSearch(Command::Hold(hit.target)));
    read(&mut rig, 20, Input::Quiet);
    read(&mut rig, 22, Input::Upper);
    read(&mut rig, 130, Input::Quiet);
    let changes: Vec<_> = events.try_iter().map(|e| e.kind).collect();
    assert!(
        changes
            .iter()
            .any(|e| matches!(e, Event::Status(s) if s.phase == Phase::HeldQuiet))
    );
    assert!(!changes.iter().any(|e| matches!(e, Event::HitStarted(_))));
    let mut ends = changes.iter().filter_map(|e| match e {
        Event::HitEnded {
            target,
            end_sample,
            active_samples,
            peak_if_dbfs,
            last_open_sample,
            interrupted,
            ..
        } => Some((
            target,
            end_sample,
            active_samples,
            peak_if_dbfs,
            last_open_sample,
            interrupted,
        )),
        _ => None,
    });
    let (id, end, active, peak, last_open, interrupted) = ends.next().unwrap();
    assert!(ends.next().is_none());
    assert_eq!(*id, hit.target);
    assert!(!interrupted && last_open < end);
    assert!(*active > 30 * READ_LEN as u64 && *active < *end - hit.start_sample);
    assert!(peak.is_some_and(|p| p.is_finite() && p < 0.0));
    assert!(rig.state.transcription.owner.is_none());
    let new = acquire(&mut rig, &events, Input::Upper);
    assert_ne!(new.target, hit.target);
    assert!(!std::sync::Arc::ptr_eq(&new.transcript, &hit.transcript));
    assert_eq!(rig.tunes.try_iter().count(), 1);
}

#[test]
#[ignore = "release-mode long search and rapid restart stress on both source paths"]
fn range_search_wraps_and_stops_without_retaining_audio_or_old_visits() {
    const READ_LIMIT: usize = 20_000;
    const VISITS: u64 = 1024;
    for mut rig in receivers() {
        rig.command(UiToDsp::SetFftEnabled(false));
        let events = start(&mut rig, wide());
        let capacity = rig.state.bufs.audio.capacity();
        let mut visits = 1;
        for _ in 0..READ_LIMIT {
            rig.read(Input::Quiet);
            rig.ui.try_iter().for_each(drop);
            rig.tunes.try_iter().for_each(drop);
            assert!(rig.state.scanner_active());
            assert_eq!(rig.state.bufs.audio.capacity(), capacity);
            assert!(rig.state.transcription.owner.is_none());
            assert!(events.take_progress().is_none());
            for event in events.try_iter() {
                match event.kind {
                    Event::Window { total: 2, .. } => {
                        assert_eq!(event.visit.serial, visits);
                        assert_eq!(event.visit.window, (visits % 2) as usize);
                        visits += 1;
                    }
                    Event::Status(_) => (),
                    other => unreachable!("unexpected event {other:?}"),
                }
            }
            if visits == VISITS {
                break;
            }
        }
        assert_eq!(visits, VISITS);
        stop(&mut rig, 1);
        assert!(matches!(events.try_recv().unwrap().kind, Event::Stopped));
        stress_restarts(&mut rig);
    }
}

fn stress_restarts(rig: &mut Rig) {
    const RESTARTS: u64 = 32;
    for session in 2..=RESTARTS + 1 {
        let next = begin(rig, session, wide());
        let first = next.try_recv().unwrap();
        assert_eq!(first.visit.session, session);
        assert!(matches!(first.kind, Event::Window { .. }));
        stop(rig, session - 1);
        assert!(rig.state.scanner_active());
        stop(rig, session);
        assert!(!rig.state.scanner_active());
        assert!(matches!(next.try_recv().unwrap().kind, Event::Stopped));
        assert!(matches!(
            next.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }
}

/// Sequential scanning cannot take the receiver from a running search.
#[test]
fn sequential_scanning_is_refused_while_range_search_runs() {
    let mut rig = Rig::new(None);
    let _events = start(&mut rig, pair());
    while rig.ui.try_recv().is_ok() {}

    rig.command(UiToDsp::SetScannerEnabled(true));

    let replies: Vec<DspToUi> = rig.ui.try_iter().collect();
    assert!(
        replies.iter().any(|event| matches!(
            event,
            DspToUi::Error(message) if message == "Stop Range Search before scanning bookmarks"
        )),
        "{replies:?}"
    );
    assert!(!rig.state.scan.scanner.is_enabled());
    assert!(
        crate::controller::cluster::range_active(&rig.state),
        "the search keeps the receiver"
    );
}
