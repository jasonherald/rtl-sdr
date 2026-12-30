use super::*;

fn rejected(events: &RangeEvents) {
    assert!(matches!(
        events.try_recv().unwrap().kind,
        Event::Rejected(_)
    ));
    assert!(matches!(
        events.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn capture_owners_and_unverified_settings_are_rejected_before_tuning() {
    let cases: &[fn(&mut Rig)] = &[
        |rig| rig.state.acars.pre_lock = Some(test_pre_lock_snapshot()),
        |rig| rig.state.orbcomm.enabled = true,
        |rig| rig.state.wefax.handoff = Some(WefaxHandoff::Tuned),
        |rig| rig.state.wefax.image = Some(sdr_radio::wefax_image::WefaxImage::new().handle()),
        |rig| rig.state.sstv.image = Some(sdr_radio::sstv_image::SstvImage::new().handle()),
        |rig| rig.state.lrpt.image = Some(sdr_radio::lrpt_image::LrptImage::new()),
        |rig| rig.state.source_id = SourceSelectionId(8),
        |rig| rig.state.source_type = SourceType::Network,
        |rig| rig.state.sample_rate = 250_000.0,
        |rig| rig.state.converter_offset_hz = 0.25,
        |rig| rig.state.radio.set_squelch_enabled(false),
        |rig| rig.command(UiToDsp::SetFmIfNrEnabled(true)),
    ];
    for case in cases {
        let mut rig = Rig::new(None);
        case(&mut rig);
        rejected(&begin(&mut rig, 1, pair()));
        assert!(rig.tunes.try_recv().is_err());
        assert!(!rig.state.scanner_active());
    }
}

#[test]
fn rejected_and_empty_plans_never_claim_the_receiver() {
    let mut rig = Rig::new(None);
    let (mut req, events) = request(1, pair());
    req.locked.insert(HOME);
    rig.command(UiToDsp::StartRangeSearch(Box::new(req)));
    rejected(&events);
    let (mut req, events) = request(2, pair());
    req.locked.extend([UPPER, LOWER]);
    rig.command(UiToDsp::StartRangeSearch(Box::new(req)));
    assert!(matches!(events.try_recv().unwrap().kind, Event::Empty));
    let mut invalid = wide();
    invalid.upper_hz = 1_900_000_000;
    invalid.spacing_hz = 1_700_000_000;
    rejected(&begin(&mut rig, 3, invalid));
    let (req, rx) = request(4, pair());
    drop(rx);
    rig.command(UiToDsp::StartRangeSearch(Box::new(req)));
    assert!(rig.tunes.try_recv().is_err());
}

#[test]
fn only_a_confirmed_tune_interrupts_a_manual_writer() {
    let dir = tempfile::tempdir().unwrap();
    for mut rig in receivers() {
        for iq in [false, true] {
            let path = dir.path().join("test.wav");
            rig.command(if iq {
                UiToDsp::StartIqRecording(path)
            } else {
                UiToDsp::StartAudioRecording(path)
            });
            let id = if iq { 3 } else { 1 };
            rig.reject
                .send(SourceError::TuneFailed("refused".into()))
                .unwrap();
            rejected(&begin(&mut rig, id, pair()));
            assert!(crate::controller::audio::recording_active(&rig.state));
            let events = begin(&mut rig, id + 1, pair());
            assert!(matches!(
                events.try_recv().unwrap().kind,
                Event::Window { .. }
            ));
            assert!(!crate::controller::audio::recording_active(&rig.state));
            assert_eq!(
                rig.ui
                    .try_iter()
                    .filter(|e| matches!(e, DspToUi::ScannerMutexStopped(_)))
                    .count(),
                1
            );
            stop(&mut rig, id + 1);
        }
    }
}

fn away(rig: &mut Rig) -> RangeEvents {
    let events = start(
        rig,
        RangeSettings {
            direction: Direction::Down,
            ..wide()
        },
    );
    assert!(rig.tunes.try_recv().unwrap() > f64::from(CENTER));
    events
}

#[test]
fn manual_tune_supersedes_parked_center_and_scheduled_recording_stays_protected() {
    for mut rig in receivers() {
        let events = away(&mut rig);
        let manual = 144_050_000.0;
        rig.command(tune_request(manual));
        assert_tune_reply(&drain(&rig.ui), Ok(()));
        assert_eq!(rig.tunes.try_iter().collect::<Vec<_>>(), [manual]);
        assert_eq!(rig.state.center_freq.to_bits(), manual.to_bits());
        assert_eq!(rig.state.channel.vfo_offset.to_bits(), 0.0_f64.to_bits());
        assert!(matches!(events.try_recv().unwrap().kind, Event::Stopped));
    }
    let mut rig = rtl::rig(None, false);
    let events = away(&mut rig);
    let pass = 137_900_000.0;
    rig.command(UiToDsp::TrySatelliteTune(pass));
    assert_eq!(rig.tunes.try_iter().collect::<Vec<_>>(), [pass]);
    assert!(matches!(events.try_recv().unwrap().kind, Event::Stopped));
    let dir = tempfile::tempdir().unwrap();
    rig.command(UiToDsp::StartSatelliteAudioRecording(
        dir.path().join("pass.wav"),
    ));
    let (mut req, rx) = request(2, pair());
    req.center_hz = 137_900_000;
    rig.command(UiToDsp::StartRangeSearch(Box::new(req)));
    rejected(&rx);
    assert!(rig.state.recording.audio_writer.is_some());
    assert!(rig.tunes.try_recv().is_err());
}

/// The texts on the screen, and the end of the search, after a `command`
/// whose tunes fail with `errors`.
fn after_refusals(errors: Vec<SourceError>, command: UiToDsp) -> (Vec<String>, Event) {
    let mut rig = Rig::new(None);
    let events = away(&mut rig);
    rig.ui.try_iter().for_each(drop);
    for error in errors {
        rig.reject.send(error).expect("a live receiver");
    }
    rig.command(command);
    let texts = rig.texts().into_iter().map(|(_, text)| text).collect();
    let last = events.try_iter().last().expect("the end of the search");
    (texts, last.kind)
}

/// The search, and the scan that restores the manual tune, each say their
/// own failure once.
#[test]
fn a_failed_tune_during_a_search_is_said_once() {
    const MANUAL: &str = "144.050 MHz: endpoint stalled";
    const HOME: &str = "146.000 MHz: endpoint stalled";
    const FAILED: &str = "Tune failed";
    const NOT_TUNED: &str = "Could not tune";
    let refused = |cause: &str| SourceError::TuneFailed(cause.into());
    let unrestorable = || SourceError::TuneRestoreFailed {
        tune: refused(MANUAL).to_string(),
        restore: HOME.into(),
    };
    let not_home = format!("Cluster scan could not restore the manual tune: {HOME}");
    let tuned = format!("Tune failed: {MANUAL}");
    let unrestored = format!("{tuned}. The previous setting could not be restored ({HOME})");
    let satellite = format!("Satellite {}", tuned.replacen('T', "t", 1));
    let manual: fn() -> UiToDsp = || tune_request(144_050_000.0);
    let pass: fn() -> UiToDsp = || UiToDsp::TrySatelliteTune(137_900_000.0);
    for (errors, command, texts, reason) in [
        (
            vec![refused(MANUAL)],
            manual,
            vec![&tuned],
            tuned.replacen(FAILED, NOT_TUNED, 1),
        ),
        (
            vec![unrestorable()],
            manual,
            vec![&unrestored],
            unrestored.replacen(FAILED, NOT_TUNED, 1),
        ),
        (
            vec![refused(MANUAL), refused(HOME)],
            manual,
            vec![&not_home, &tuned],
            not_home.clone(),
        ),
        (
            vec![refused(MANUAL), refused(HOME)],
            pass,
            vec![&not_home, &satellite],
            not_home.clone(),
        ),
    ] {
        let (shown, last) = after_refusals(errors, command());
        assert_eq!(shown.iter().collect::<Vec<_>>(), texts);
        assert!(
            matches!(&last, Event::Failed(text) if *text == reason),
            "{last:?}"
        );
    }
}

/// The first window and a later one.
#[test]
fn a_refused_hop_says_that_the_tune_failed() {
    for (index, cause) in HOP_CAUSES.into_iter().enumerate() {
        let refused = || SourceError::TuneFailed(cause.into());
        let reason = format!("Could not tune: {cause}");
        let mut rig = receivers().nth(index).expect("a receiver");
        rig.reject.send(refused()).expect("a live receiver");
        let first = begin(&mut rig, 1, far()).try_recv().expect("an answer");
        assert!(
            matches!(&first.kind, Event::Rejected(text) if *text == reason),
            "{first:?}"
        );
        let events = begin(&mut rig, 2, wide());
        rig.reject.send(refused()).expect("a live receiver");
        read(&mut rig, MAX_PROBE_READS, Input::Quiet);
        let last = events.try_iter().last().expect("the end of the search");
        assert!(
            matches!(&last.kind, Event::Failed(text) if *text == reason),
            "{last:?}"
        );
    }
}

#[test]
fn a_failed_manual_takeover_returns_home_and_failed_restore_stops_playback() {
    for mut rig in receivers() {
        let events = away(&mut rig);
        rig.reject
            .send(SourceError::TuneFailed("manual".into()))
            .unwrap();
        rig.command(tune_request(144_050_000.0));
        assert_tune_reply(
            &drain(&rig.ui),
            Err(crate::messages::TuneRejection {
                requested_hz: 144_050_000.0,
                center_hz: f64::from(CENTER),
                vfo_hz: MANUAL_OFFSET,
            }),
        );
        assert_eq!(
            rig.tunes.try_iter().collect::<Vec<_>>(),
            [144_050_000.0, f64::from(CENTER)]
        );
        assert!(matches!(events.try_recv().unwrap().kind, Event::Failed(_)));
        assert!(rig.state.running);
        assert_eq!(
            rig.state.channel.vfo_offset.to_bits(),
            MANUAL_OFFSET.to_bits()
        );
    }
    for mut rig in receivers() {
        let events = away(&mut rig);
        rig.reject
            .send(SourceError::TuneFailed("restore".into()))
            .unwrap();
        stop(&mut rig, 1);
        assert!(matches!(events.try_recv().unwrap().kind, Event::Failed(_)));
        assert!(rig.state.scan.cluster.is_none() && !rig.state.running);
        assert_eq!(rig.state.center_freq.to_bits(), f64::from(CENTER).to_bits());
    }
}

#[test]
fn gap_edit_or_lost_subscriber_retires_before_processing_more_iq() {
    for mut rig in receivers() {
        let events = away(&mut rig);
        rig.read(Input::Gap);
        assert!(matches!(events.try_recv().unwrap().kind, Event::Failed(_)));
        assert!(rig.state.scan.cluster.is_none());
        assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
    }
    for mut rig in receivers() {
        drop(away(&mut rig));
        rig.read(Input::Upper);
        assert!(rig.state.scan.cluster.is_none());
        assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
    }
    let mut rig = Rig::new(None);
    let events = start(&mut rig, pair());
    rig.command(UiToDsp::SetSquelchEnabled(false));
    assert!(matches!(events.try_recv().unwrap().kind, Event::Stopped));
    assert!(!rig.state.scanner_active());
}

#[test]
fn range_and_bookmark_scanning_never_steal_each_others_receiver() {
    let mut rig = Rig::new(None);
    let engine = rig.start(false);
    rejected(&begin(&mut rig, 1, pair()));
    rig.command(UiToDsp::SetScannerEnabled(false));
    drop(engine);
    let events = begin(&mut rig, 2, pair());
    rig.command(UiToDsp::UpdateScannerChannels(vec![bookmark(OFFSET)]));
    rig.command(UiToDsp::SetScannerEnabled(true));
    assert!(!rig.state.scan.scanner.is_enabled());
    rig.request(|_| {}).assert_rejected();
    assert_eq!(
        acquire(&mut rig, &events, Input::Upper).target.frequency_hz,
        UPPER
    );
}

#[test]
fn accepted_lockout_replans_by_hz_and_last_exclusion_restores_home() {
    let mut rig = Rig::new(None);
    let events = start(&mut rig, pair());
    for (signal, hz) in [(Input::Upper, UPPER), (Input::Lower, LOWER)] {
        let target = acquire(&mut rig, &events, signal).target;
        assert_eq!(target.frequency_hz, hz);
        rig.command(UiToDsp::RangeSearch(Command::Lockout(target)));
        assert!(
            matches!(events.try_recv().unwrap().kind, Event::HitEnded {target: id,..} if id == target)
        );
        assert!(matches!(events.try_recv().unwrap().kind, Event::LockedOut(value) if value == hz));
    }
    assert!(matches!(events.try_recv().unwrap().kind, Event::Empty));
    assert!(!rig.state.scanner_active());
    assert_eq!(rig.tunes.try_iter().count(), 1);
}

#[test]
fn a_delayed_confirmation_does_not_publish_early_or_claim_an_abandoned_request() {
    for abandoned in [false, true] {
        let (release, wait) = mpsc::channel();
        let mut rig = Rig::live(|mut source| {
            source.confirm = Some(wait);
            Box::new(source)
        });
        let (req, events) = request(
            1,
            RangeSettings {
                direction: Direction::Down,
                ..wide()
            },
        );
        let tunes = rig.tunes;
        let observer = std::thread::spawn(move || {
            let hz = tunes
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            assert!(hz > f64::from(CENTER));
            assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
            let kept = if abandoned {
                drop(events);
                None
            } else {
                Some(events)
            };
            release.send(()).unwrap();
            (kept, tunes)
        });
        handle_command(
            &mut rig.state,
            &rig.tx,
            UiToDsp::StartRangeSearch(Box::new(req)),
        );
        let (events, tunes) = observer.join().unwrap();
        assert_eq!(rig.state.scanner_active(), !abandoned);
        if let Some(events) = events {
            assert!(matches!(
                events.try_recv().unwrap().kind,
                Event::Window { .. }
            ));
            assert!(tunes.try_recv().is_err());
        } else {
            assert_eq!(tunes.try_recv(), Ok(f64::from(CENTER)));
            assert!(rig.state.transcription.owner.is_none());
        }
    }
}

#[test]
fn stale_rtl_ack_or_failed_airspy_rollback_is_never_a_window() {
    let mut rtl = rtl::rig(None, true);
    rejected(&begin(&mut rtl, 1, pair()));
    assert!(!rtl.state.scanner_active());
    let mut rig = Rig::new(Some(SourceError::TuneRestoreFailed {
        tune: "refused".into(),
        restore: "lost".into(),
    }));
    rejected(&begin(&mut rig, 1, pair()));
    assert!(!rig.state.running && !rig.state.scanner_active());
}

#[test]
fn converter_changes_physical_center_once_and_geometry_drift_aborts_the_visit() {
    let mut rig = Rig::new(None);
    rig.state.converter_offset_hz = 120_000_000.0;
    let events = begin(&mut rig, 1, pair());
    assert!(matches!(
        events.try_recv().unwrap().kind,
        Event::Window {
            center_hz: HOME,
            tuner_hz: 266_000_000,
            ..
        }
    ));
    assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
    rig.state.sample_rate = 250_000.0;
    rig.read(Input::Upper);
    assert!(matches!(events.try_recv().unwrap().kind, Event::Failed(_)));
    assert!(rig.state.scan.cluster.is_none());
}

#[test]
fn physical_limits_and_a_gap_in_a_later_window_reject_before_first_tune() {
    const LIMITED: std::ops::RangeInclusive<u32> = 100_000_000..=146_400_000;
    const CASES: &[&[std::ops::RangeInclusive<u32>]] = &[
        &[],
        &[LIMITED],
        &[100_000_000..=146_400_000, 147_500_000..=160_000_000],
    ];
    for &bands in CASES {
        let mut rig = Rig::live(|mut source| {
            source.bands = bands;
            Box::new(source)
        });
        rejected(&begin(&mut rig, 1, wide()));
        assert!(rig.tunes.try_recv().is_err());
    }
}

fn preview(rig: &mut Rig) -> crate::messages::RangeReceiver {
    let (tx, rx) = mpsc::sync_channel(1);
    rig.command(UiToDsp::InspectRange(tx));
    rx.try_recv().unwrap().unwrap()
}

#[test]
fn preview_reports_squelch_and_ownership_without_stealing_or_retuning() {
    for mut rig in receivers() {
        rig.state.radio.set_squelch_enabled(false);
        assert!(preview(&mut rig).unavailable.unwrap().contains("squelch"));
        rig.state.radio.set_squelch_enabled(true);
        let snapshot = preview(&mut rig);
        assert!(snapshot.unavailable.is_none());
        assert!(rig.tunes.try_recv().is_err());
        let (req, events) = request(1, pair());
        let plan = snapshot.plan(req.grid, &req.locked).unwrap();
        let count = plan.window_count();
        rig.command(UiToDsp::StartRangeSearch(Box::new(req.with_preview(plan))));
        assert!(
            matches!(events.try_recv().unwrap().kind, Event::Window {total, ..} if total == count)
        );
        assert!(preview(&mut rig).unavailable.is_some());
        rig.command(UiToDsp::SetFftEnabled(false));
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
    }
}

#[test]
fn changed_converter_refuses_an_otherwise_valid_preview_before_taking_over() {
    let mut rig = Rig::new(None);
    let snapshot = preview(&mut rig);
    let (req, events) = request(1, pair());
    let plan = snapshot.plan(req.grid, &req.locked).unwrap();
    rig.state.converter_offset_hz = 1_000_000.0;
    rig.command(UiToDsp::StartRangeSearch(Box::new(req.with_preview(plan))));
    rejected(&events);
    assert!(rig.tunes.try_recv().is_err());
    assert_eq!(
        rig.state.channel.vfo_offset.to_bits(),
        MANUAL_OFFSET.to_bits()
    );
}

#[test]
fn start_checks_grid_and_lockouts_against_the_prepared_windows_before_tuning() {
    for change_grid in [true, false] {
        let mut rig = Rig::new(None);
        let (mut req, events) = request(1, pair());
        let plan = preview(&mut rig).plan(req.grid, &req.locked).unwrap();
        if change_grid {
            req.grid = wide().grid().unwrap();
        } else {
            req.locked.insert(LOWER);
        }
        rig.command(UiToDsp::StartRangeSearch(Box::new(req.with_preview(plan))));
        rejected(&events);
        assert!(rig.tunes.try_recv().is_err());
    }
}
