use super::*;

fn ctx(enabled: bool, present: bool, wefax: WefaxState) -> TickCtx {
    TickCtx {
        enabled,
        choice: StationChoice::Auto,
        user_lat: 30.0,
        user_lon: -90.0,
        now_min: 0, // ticks are sample-free; monotone counter
        wefax_state: wefax,
        fax_present: present,
        saved_tune: SavedTune::default(),
    }
}

/// Margin (in ticks) beyond `IDLE_LOCK_TIMEOUT_TICKS` used to prove a
/// phasing-seen lock holds well past that short timeout. Arbitrary — just
/// needs to be > 0 and clear of the timeout boundary itself.
const POST_IDLE_TIMEOUT_MARGIN_TICKS: u32 = 4;

#[test]
fn one_pass_visits_each_selected_channel_once_and_restores() {
    for choice in [StationChoice::Auto, StationChoice::Pinned("NMF Boston")] {
        let make_ctx = || TickCtx {
            choice,
            ..ctx(true, false, WefaxState::Idle)
        };
        let expected = WefaxCatcher::build_candidates(&make_ctx());
        let mut c = WefaxCatcher::new();
        c.scan_once();
        for channel in expected {
            assert_eq!(
                c.tick(make_ctx()),
                [Action::ResetDecoder, Action::Tune(channel.freq_hz)]
            );
            // A queued save from a previous tune cannot end the search.
            c.chart_received();
            for _ in 1..SCAN_DWELL_TICKS {
                assert_eq!(c.tick(make_ctx()), [] as [Action; 0]);
            }
        }
        assert!(matches!(
            c.tick(make_ctx()).as_slice(),
            [
                Action::ResetDecoder,
                Action::RestoreTune(_),
                Action::Toast(_)
            ]
        ));
        assert!(matches!(c.state(), CatcherState::Idle));
        assert!(!c.is_single_pass());
    }
}

#[test]
fn single_pass_exits_after_false_locks_instead_of_repeating() {
    let mut c = WefaxCatcher::new();
    c.scan_once();
    let tick = || ctx(true, true, WefaxState::Idle);
    let n = WefaxCatcher::build_candidates(&tick()).len();
    let mut tunes = 0;
    for _ in 0..=n * (IDLE_LOCK_TIMEOUT_TICKS as usize + 1) {
        for action in c.tick(tick()) {
            match action {
                Action::Tune(_) => tunes += 1,
                Action::RestoreTune(_) => {
                    assert_eq!(tunes, n);
                    return;
                }
                _ => {}
            }
        }
    }
    panic!("did not restore the original tune");
}

#[test]
fn enable_snapshots_tune_and_starts_scanning() {
    let mut c = WefaxCatcher::new();
    let acts = c.tick(ctx(true, false, WefaxState::Idle));
    let freq = match c.state() {
        CatcherState::Scanning {
            candidates, idx, ..
        } => candidates[*idx].freq_hz,
        other => panic!("expected Scanning, got {other:?}"),
    };
    // Drop the previous chart before tuning the next channel.
    assert_eq!(acts, vec![Action::ResetDecoder, Action::Tune(freq),]);
}

#[test]
fn presence_on_a_channel_locks_it() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle)); // -> Scanning
    // let the dwell elapse with no signal would advance; now signal appears
    let _ = c.tick(ctx(true, true, WefaxState::Idle));
    assert!(matches!(c.state(), CatcherState::Locked { .. }));
}

#[test]
fn locked_transitions_to_imaging_and_opens_viewer() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle));
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked
    let acts = c.tick(ctx(true, true, WefaxState::Imaging));
    assert!(matches!(c.state(), CatcherState::Imaging { .. }));
    assert_eq!(acts, vec![Action::OpenViewer]);
}

#[test]
fn imaging_then_complete_saves_and_stays() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle));
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked
    c.tick(ctx(true, true, WefaxState::Imaging)); // Imaging (viewer opens)
    let acts = c.tick(ctx(true, true, WefaxState::Stopped)); // complete
    assert_eq!(acts, vec![Action::SavePng(PathBuf::new())]);
    // stays on the working channel (not back to a fresh scan rotation)
    assert!(matches!(
        c.state(),
        CatcherState::Locked { .. } | CatcherState::Imaging { .. }
    ));
}

#[test]
fn disable_restores_the_tune_captured_at_enable_not_the_disable_ticks_ctx() {
    let mut c = WefaxCatcher::new();
    let enable_saved = SavedTune {
        airspy_request: None,
        center_hz: 14_346_000.0,
        demod_mode: sdr_types::DemodMode::Usb,
        bandwidth_hz: 3_000.0,
        vfo_offset_hz: -1_700.0,
    };
    let mut enable_ctx = ctx(true, false, WefaxState::Idle);
    enable_ctx.saved_tune = enable_saved.clone();
    c.tick(enable_ctx);

    // The disabling tick's ctx carries a DIFFERENT saved_tune. The
    // machine must restore the snapshot captured at enable time, not
    // this one — it is self-contained, not dependent on the caller
    // re-supplying an unchanged saved_tune every tick.
    let mut disable_ctx = ctx(false, false, WefaxState::Idle);
    disable_ctx.saved_tune = SavedTune {
        airspy_request: None,
        center_hz: 999.0,
        demod_mode: sdr_types::DemodMode::Nfm,
        bandwidth_hz: 12_500.0,
        vfo_offset_hz: 100.0,
    };
    let acts = c.tick(disable_ctx);

    assert_eq!(acts, vec![Action::RestoreTune(enable_saved)]);
    assert!(matches!(c.state(), CatcherState::Idle));
}

#[test]
fn disable_while_already_idle_is_a_noop() {
    let mut c = WefaxCatcher::new();
    let acts = c.tick(ctx(false, false, WefaxState::Idle));
    assert_eq!(acts, [] as [Action; 0]);
    assert!(matches!(c.state(), CatcherState::Idle));
}

#[test]
fn disable_from_locked_restores_tune_and_idles() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle));
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked
    let acts = c.tick(ctx(false, false, WefaxState::Idle));
    assert!(acts.iter().any(|a| matches!(a, Action::RestoreTune(_))));
    assert!(matches!(c.state(), CatcherState::Idle));
}

#[test]
fn disable_from_imaging_restores_tune_and_idles() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle));
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked
    c.tick(ctx(true, true, WefaxState::Imaging)); // Imaging
    let acts = c.tick(ctx(false, false, WefaxState::Imaging));
    assert!(acts.iter().any(|a| matches!(a, Action::RestoreTune(_))));
    assert!(matches!(c.state(), CatcherState::Idle));
}

#[test]
fn false_lock_times_out_back_to_scanning() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle));
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked
    // presence drops and stays down past the lock timeout, no imaging
    for _ in 0..=LOCK_TIMEOUT_TICKS {
        c.tick(ctx(true, false, WefaxState::Idle));
    }
    assert!(matches!(c.state(), CatcherState::Scanning { .. }));
}

#[test]
fn locked_without_presence_increments_waited_before_timeout() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle));
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked, waited=0
    c.tick(ctx(true, false, WefaxState::Idle)); // waited=1
    match c.state() {
        CatcherState::Locked { waited, .. } => assert_eq!(*waited, 1),
        other => panic!("expected Locked, got {other:?}"),
    }
}

#[test]
fn imaging_brief_presence_flicker_does_not_abort() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle));
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked
    c.tick(ctx(true, true, WefaxState::Imaging)); // Imaging, lost=0

    // A one-tick flicker (detector false-negative, e.g. over a
    // blank/white image region) must NOT abort the in-progress chart.
    let acts = c.tick(ctx(true, false, WefaxState::Imaging)); // lost=1
    assert!(matches!(c.state(), CatcherState::Imaging { .. }));
    assert_eq!(acts, [] as [Action; 0]);

    // Presence returns before the debounce threshold; `lost` resets.
    c.tick(ctx(true, true, WefaxState::Imaging));
    match c.state() {
        CatcherState::Imaging { lost, .. } => assert_eq!(*lost, 0),
        other => panic!("expected Imaging, got {other:?}"),
    }
}

#[test]
fn imaging_sustained_presence_loss_returns_to_scanning() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle));
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked
    c.tick(ctx(true, true, WefaxState::Imaging)); // Imaging, lost=0

    let mut acts = Vec::new();
    for _ in 0..IMAGING_LOSS_TICKS {
        acts = c.tick(ctx(true, false, WefaxState::Imaging));
    }
    assert!(matches!(c.state(), CatcherState::Scanning { .. }));
    assert!(acts.iter().any(|a| matches!(a, Action::Tune(_))));
}

#[test]
fn dwell_advances_to_next_candidate_after_dwell_ticks() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle)); // enable -> Scanning idx0
    let first_freq = match c.state() {
        CatcherState::Scanning {
            candidates, idx, ..
        } => candidates[*idx].freq_hz,
        other => panic!("expected Scanning, got {other:?}"),
    };
    let mut acts = Vec::new();
    for _ in 0..SCAN_DWELL_TICKS {
        acts = c.tick(ctx(true, false, WefaxState::Idle));
    }
    match c.state() {
        CatcherState::Scanning {
            candidates,
            idx,
            dwell,
            ..
        } => {
            assert_eq!(*dwell, 0);
            assert_ne!(candidates[*idx].freq_hz, first_freq);
            assert_eq!(
                acts,
                vec![Action::ResetDecoder, Action::Tune(candidates[*idx].freq_hz),]
            );
        }
        other => panic!("expected Scanning, got {other:?}"),
    }
}

#[test]
fn scanning_dwell_increments_without_retune_before_elapsed() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle)); // -> Scanning idx0 dwell0
    let acts = c.tick(ctx(true, false, WefaxState::Idle)); // dwell1, no retune (SCAN_DWELL_TICKS=3)
    assert!(!acts.iter().any(|a| matches!(a, Action::Tune(_))));
    match c.state() {
        CatcherState::Scanning { idx, dwell, .. } => {
            assert_eq!(*idx, 0);
            assert_eq!(*dwell, 1);
        }
        other => panic!("expected Scanning, got {other:?}"),
    }
}

#[test]
fn empty_rotation_no_candidates_toasts_and_stays_idle() {
    let mut c = WefaxCatcher::new();
    let mut tctx = ctx(true, false, WefaxState::Idle);
    tctx.choice = StationChoice::Pinned("Nonexistent Station");
    let acts = c.tick(tctx);
    assert!(matches!(c.state(), CatcherState::Idle));
    assert!(acts.iter().any(|a| matches!(a, Action::Toast(_))));
}

#[test]
fn pinned_choice_filters_candidates_to_one_station() {
    let mut c = WefaxCatcher::new();
    let mut tctx = ctx(true, false, WefaxState::Idle);
    tctx.choice = StationChoice::Pinned("NMG New Orleans");
    c.tick(tctx);
    match c.state() {
        CatcherState::Scanning { candidates, .. } => {
            assert_ne!(candidates.as_slice(), []);
            assert!(candidates.iter().all(|c| c.station == "NMG New Orleans"));
        }
        other => panic!("expected Scanning, got {other:?}"),
    }
}

#[test]
fn scheduled_channels_outrank_nearer_idle_ones_but_keep_off_schedule_fallbacks() {
    let mut t = ctx(true, false, WefaxState::Idle);
    t.now_min = 3 * 60 + 30; // New Orleans is between broadcasts.
    let candidates = WefaxCatcher::build_candidates(&t);
    assert_eq!(candidates.len(), 17);
    assert_eq!(candidates[0].freq_hz, 4_235_000);
    t.choice = StationChoice::Pinned("NMF Boston");
    let ranked = |t: &TickCtx| {
        WefaxCatcher::build_candidates(t)
            .iter()
            .map(|c| c.freq_hz)
            .collect::<Vec<_>>()
    };
    assert_eq!(ranked(&t), [4_235_000, 6_340_500, 9_110_000, 12_750_000]);
    t.now_min = 14 * 60;
    assert_eq!(ranked(&t), [6_340_500, 9_110_000, 12_750_000, 4_235_000]);
}

#[test]
fn next_rotation_uses_the_new_window_without_losing_the_original_tune() {
    let mut catcher = WefaxCatcher::new();
    let args = |minute| TickCtx {
        choice: StationChoice::Pinned("NMF Boston"),
        now_min: minute,
        ..ctx(true, false, WefaxState::Idle)
    };
    let mut start = args(13 * 60 + 59);
    start.saved_tune.center_hz = 14_230_000.0;
    assert_eq!(
        catcher.tick(start),
        [Action::ResetDecoder, Action::Tune(4_235_000)]
    );
    let mut actions = vec![];
    for _ in 0..4 * SCAN_DWELL_TICKS {
        actions = catcher.tick(args(14 * 60));
    }
    assert_eq!(actions, [Action::ResetDecoder, Action::Tune(6_340_500)]);
    assert_eq!(catcher.release_tune().unwrap().center_hz, 14_230_000.0);
}

#[test]
fn default_impl_matches_new() {
    let c = WefaxCatcher::default();
    assert!(matches!(c.state(), CatcherState::Idle));
}

/// FIX 1(a) / #914: a channel that keeps presence true but never reaches
/// `Imaging` (a birdie, or an in-band carrier with no chart) must NOT
/// hang in `Locked` forever. Since the decoder never reaches `Phasing`
/// either, the much shorter `IDLE_LOCK_TIMEOUT_TICKS` timeout resumes
/// scanning at the NEXT candidate, rather than the full `LOCK_MAX_TICKS`
/// ceiling. (This exercises the never-phasing / `IDLE_LOCK_TIMEOUT_TICKS`
/// path specifically — see `locked_holds_to_lock_max_ticks_boundary_once_phasing_seen`
/// for the phasing-seen / `LOCK_MAX_TICKS` boundary.)
#[test]
fn locked_never_phasing_resumes_at_idle_timeout() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle)); // Scanning idx0
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked idx0, waited0
    let next = match c.state() {
        CatcherState::Locked {
            candidates, idx, ..
        } => {
            assert_eq!(*idx, 0);
            candidates[(idx + 1) % candidates.len()].clone()
        }
        other => panic!("expected Locked, got {other:?}"),
    };

    // Presence STAYS true but the decoder never reaches Phasing/Imaging.
    let mut acts = Vec::new();
    for _ in 0..IDLE_LOCK_TIMEOUT_TICKS {
        acts = c.tick(ctx(true, true, WefaxState::Idle));
        if matches!(c.state(), CatcherState::Scanning { .. }) {
            break;
        }
    }
    assert!(
        matches!(c.state(), CatcherState::Scanning { .. }),
        "present-but-never-phasing must not hang in Locked"
    );
    assert_eq!(
        acts,
        vec![Action::ResetDecoder, Action::Tune(next.freq_hz),],
        "resumes on the NEXT candidate, not index 0"
    );
    match c.state() {
        CatcherState::Scanning {
            candidates, idx, ..
        } => {
            assert_ne!(*idx, 0, "must have advanced past candidate 0");
            assert_eq!(candidates[*idx].freq_hz, next.freq_hz);
        }
        other => panic!("expected Scanning, got {other:?}"),
    }
}

/// #914: a channel that never phases rescans at the short
/// `IDLE_LOCK_TIMEOUT_TICKS`, not the full `LOCK_MAX_TICKS` ceiling —
/// this is the actual "steady carrier" symptom from live IQ captures.
#[test]
fn locked_carrier_without_phasing_rescans_at_idle_timeout() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle)); // Scanning idx0
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked idx0, waited0
    let (start_idx, next) = match c.state() {
        CatcherState::Locked {
            candidates, idx, ..
        } => (*idx, candidates[(idx + 1) % candidates.len()].clone()),
        other => panic!("expected Locked, got {other:?}"),
    };

    // Presence stays true, decoder stays Idle (carrier, no preamble) for
    // IDLE_LOCK_TIMEOUT_TICKS - 1 ticks: must still be Locked.
    for _ in 0..IDLE_LOCK_TIMEOUT_TICKS - 1 {
        c.tick(ctx(true, true, WefaxState::Idle));
        assert!(
            matches!(c.state(), CatcherState::Locked { .. }),
            "must not rescan before IDLE_LOCK_TIMEOUT_TICKS"
        );
    }
    match c.state() {
        CatcherState::Locked { idx, .. } => assert_eq!(*idx, start_idx),
        other => panic!("expected Locked, got {other:?}"),
    }

    // The tick that reaches IDLE_LOCK_TIMEOUT_TICKS rescans to the NEXT
    // candidate, not index 0.
    let acts = c.tick(ctx(true, true, WefaxState::Idle));
    assert!(matches!(c.state(), CatcherState::Scanning { .. }));
    assert_eq!(
        acts,
        vec![Action::ResetDecoder, Action::Tune(next.freq_hz),]
    );
}

/// #914: once the decoder has reached `Phasing` at least once, the lock
/// is held toward the full `LOCK_MAX_TICKS` ceiling even if it later
/// drops back to `Idle` (e.g. between phasing and confirmed imaging) —
/// it must NOT rescan at the short idle timeout.
#[test]
fn locked_holds_past_idle_timeout_once_phasing_seen() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle)); // Scanning idx0
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked idx0

    // A couple of ticks actually phasing.
    c.tick(ctx(true, true, WefaxState::Phasing));
    c.tick(ctx(true, true, WefaxState::Phasing));

    // Then back to Idle (e.g. a brief re-detect gap) for well past
    // IDLE_LOCK_TIMEOUT_TICKS more ticks — must still be Locked, holding
    // toward LOCK_MAX_TICKS instead.
    for _ in 0..(IDLE_LOCK_TIMEOUT_TICKS + POST_IDLE_TIMEOUT_MARGIN_TICKS) {
        c.tick(ctx(true, true, WefaxState::Idle));
    }
    assert!(
        matches!(c.state(), CatcherState::Locked { .. }),
        "must hold toward LOCK_MAX_TICKS once phasing has been observed"
    );
}

/// #914: once phasing has been observed, the lock holds toward the full
/// `LOCK_MAX_TICKS` ceiling and rescans at EXACTLY that boundary tick — not
/// one tick early or late. Counterpart to
/// `locked_never_phasing_resumes_at_idle_timeout`, which pins the same
/// exact-boundary behavior for the shorter `IDLE_LOCK_TIMEOUT_TICKS` path.
#[test]
fn locked_holds_to_lock_max_ticks_boundary_once_phasing_seen() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle)); // Scanning idx0
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked idx0, waited=0
    let (start_idx, next) = match c.state() {
        CatcherState::Locked {
            candidates, idx, ..
        } => (*idx, candidates[(idx + 1) % candidates.len()].clone()),
        other => panic!("expected Locked, got {other:?}"),
    };

    // One tick actually phasing: sets `saw_phasing`, switching the ceiling
    // to LOCK_MAX_TICKS starting with this very tick (waited 0 -> 1).
    c.tick(ctx(true, true, WefaxState::Phasing));

    // Drop back to Idle (carrier holds, no further phasing) for the rest of
    // the ceiling: must stay Locked through tick LOCK_MAX_TICKS - 1.
    for _ in 0..(LOCK_MAX_TICKS - 2) {
        c.tick(ctx(true, true, WefaxState::Idle));
        assert!(
            matches!(c.state(), CatcherState::Locked { .. }),
            "must not rescan before LOCK_MAX_TICKS"
        );
    }
    match c.state() {
        CatcherState::Locked { idx, .. } => assert_eq!(*idx, start_idx),
        other => panic!("expected Locked, got {other:?}"),
    }

    // The tick that reaches LOCK_MAX_TICKS rescans to the NEXT candidate,
    // not index 0.
    let acts = c.tick(ctx(true, true, WefaxState::Idle));
    assert!(matches!(c.state(), CatcherState::Scanning { .. }));
    assert_eq!(
        acts,
        vec![Action::ResetDecoder, Action::Tune(next.freq_hz),]
    );
}

/// #914: a real chart phasing then reaching `Imaging` still opens the
/// viewer as before — the phasing-aware timeout must not interfere with
/// the happy path.
#[test]
fn locked_reaches_imaging_from_phasing() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle)); // Scanning idx0
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked idx0
    c.tick(ctx(true, true, WefaxState::Phasing));
    let acts = c.tick(ctx(true, true, WefaxState::Imaging));
    assert!(matches!(c.state(), CatcherState::Imaging { .. }));
    assert_eq!(acts, vec![Action::OpenViewer]);
}

/// FIX 1(b): a false lock via a presence DROP must resume at the next
/// candidate too, not restart the rotation at index 0.
#[test]
fn false_lock_presence_drop_resumes_at_next_candidate() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle)); // Scanning idx0
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked idx0
    let next = match c.state() {
        CatcherState::Locked {
            candidates, idx, ..
        } => candidates[(idx + 1) % candidates.len()].clone(),
        other => panic!("expected Locked, got {other:?}"),
    };

    let mut acts = Vec::new();
    for _ in 0..LOCK_TIMEOUT_TICKS {
        acts = c.tick(ctx(true, false, WefaxState::Idle));
        if matches!(c.state(), CatcherState::Scanning { .. }) {
            break;
        }
    }
    assert!(matches!(c.state(), CatcherState::Scanning { .. }));
    assert_eq!(
        acts,
        vec![Action::ResetDecoder, Action::Tune(next.freq_hz),],
        "false lock resumes on the NEXT candidate, not index 0"
    );
}

/// FIX 1(b): a candidate 0 that persistently trips presence but never
/// images must not starve later candidates — each hard-ceiling timeout
/// advances the rotation (0 -> 1 -> 2 ...), never resetting to 0.
#[test]
fn persistent_false_lock_does_not_starve_later_candidates() {
    let mut c = WefaxCatcher::new();
    c.tick(ctx(true, false, WefaxState::Idle));
    c.tick(ctx(true, true, WefaxState::Idle)); // Locked idx0

    let mut resumed_indices = Vec::new();
    // Drive well past two hard ceilings; presence stays true, no imaging.
    for _ in 0..(LOCK_MAX_TICKS * 2 + 10) {
        c.tick(ctx(true, true, WefaxState::Idle));
        if let CatcherState::Scanning { idx, dwell, .. } = c.state()
            && *dwell == 0
        {
            resumed_indices.push(*idx);
        }
    }
    assert!(
        resumed_indices.contains(&1),
        "must resume at candidate 1, not restart at 0: {resumed_indices:?}"
    );
    assert!(
        resumed_indices.contains(&2),
        "must keep advancing past 1 to 2: {resumed_indices:?}"
    );
    assert!(
        !resumed_indices.iter().all(|&i| i == 0),
        "must never be stuck on candidate 0: {resumed_indices:?}"
    );
}
