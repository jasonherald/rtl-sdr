use super::*;
use crate::sidebar::satellites_recorder::{default_tune, synthetic_meteor_m2_3, test_time};
use crate::sidebar::wefax_catcher::CatcherState;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, mpsc};

mod cancellation;

fn imaging_receiver() -> (Rc<AppState>, mpsc::Receiver<UiToDsp>) {
    let (tx, rx) = mpsc::channel();
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let state = AppState::new_shared(tx, Arc::new(config));
    state.is_running.set(true);
    state.wefax_enabled.set(true);
    state.wefax_catcher.borrow_mut().force_imaging_for_test();
    state.wefax_present.set(true);
    state.demod_mode.set(DemodMode::Wefax);
    (state, rx)
}

fn advance(state: &AppState, elapsed: i64) -> Vec<Action> {
    let now = test_time();
    let pass = synthetic_meteor_m2_3(now, 0, 600, 75.0);
    let saved = SavedTune {
        freq_hz: 14_230_000.0,
        mode: DemodMode::Usb,
        vfo_offset_hz: -1_250.0,
        bandwidth_hz: 3_100,
        ..default_tune()
    };
    state.auto_recorder.borrow_mut().tick(
        now + jiff::SignedDuration::from_secs(elapsed),
        &[pass],
        true,
        false,
        25.0,
        saved,
    )
}

fn request_transfer(state: &AppState, rx: &mpsc::Receiver<UiToDsp>) {
    dispatch_start(state, advance(state, 0), &|_| {
        unreachable!("unconfirmed start")
    });
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::TrySatelliteTune(_))));
    assert!(state.satellite_tune_pending());
    assert!(state.wefax_present.get());
}

#[test]
fn wefax_failed_hardware_recovery_does_not_rearm_decoders_on_a_stopping_source() {
    let (state, rx) = imaging_receiver();
    state.acars_was_engaged_pre_pass.set(true);
    request_transfer(&state, &rx);
    let error = sdr_types::SourceError::TuneRestoreFailed {
        tune: "PLL unlocked".into(),
        restore: "device lost".into(),
    };
    let message = finish_wefax_handoff(&state, Err(error.into())).expect_err("recovery failed");
    assert!(message.contains("PLL unlocked") && message.contains("device lost"));
    assert!(!state.is_running.get() && !state.satellite_owns_receiver());
    interrupt_on_stop(&state, None);
    assert!(advance(&state, 1).is_empty());
    assert!(rx.try_recv().is_err());
}

#[test]
fn wefax_rejected_tune_preserves_imaging_and_never_finalizes_the_attempt() {
    let (state, rx) = imaging_receiver();
    request_transfer(&state, &rx);
    assert!(finish_wefax_handoff(&state, Err(SatelliteTuneError::Locked)).is_err());
    assert!(!state.satellite_owns_receiver());
    assert!(state.wefax_present.get());
    assert!(matches!(
        state.wefax_catcher.borrow().state(),
        CatcherState::Imaging { .. }
    ));
    assert!(finish_wefax_handoff(&state, Ok(())).is_ok());
    for elapsed in [1, 600, 601] {
        assert!(advance(&state, elapsed).is_empty());
    }
    assert!(rx.try_recv().is_err());
}

fn recording_interpreter(
    state: &Rc<AppState>,
    log: &Rc<RefCell<Vec<Action>>>,
) -> Rc<dyn Fn(Action)> {
    let interpret: Rc<dyn Fn(Action)> = {
        let state = Rc::clone(state);
        let log = Rc::clone(log);
        Rc::new(move |action| match action {
            Action::StartAutoRecord { .. } => wefax::begin_satellite_pass(&state),
            Action::RestoreTune(saved) => restore_pass(&state, saved, |tune| {
                assert!(state.satellite_owns_receiver());
                log.borrow_mut().push(Action::RestoreTune(tune));
            }),
            Action::SaveLrptPass { .. } => log.borrow_mut().push(action),
            _ => {}
        })
    };
    state
        .recorder_action_interpreter
        .replace(Some(Rc::downgrade(&interpret)));
    interpret
}

#[test]
fn recording_filters_restore_an_accepted_wefax_tune_without_starting_lrpt() {
    let (state, rx) = imaging_receiver();
    let log = Rc::new(RefCell::new(Vec::new()));
    let restore = recording_interpreter(&state, &log);
    let interpret: Rc<dyn Fn(Action)> = Rc::new(move |action| {
        assert!(matches!(action, Action::RestoreTune(_)));
        restore(action);
    });
    state
        .recorder_action_interpreter
        .replace(Some(Rc::downgrade(&interpret)));
    request_transfer(&state, &rx);
    state.auto_recorder.borrow_mut().filters.protocols.clear();
    finish_wefax_handoff(&state, Ok(())).expect("accepted tune");
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::RestoreSatelliteTune(14_230_000.0))
    ));
    assert!(state.satellite_tune_pending() && state.satellite_blocks_tuning());
    assert!(log.borrow().is_empty());
    finish_restore(&state);
    assert!(state.wefax_enabled.get() && !state.satellite_owns_receiver());
    for elapsed in [1, 600, 601] {
        assert!(advance(&state, elapsed).is_empty());
    }
    assert!(matches!(log.borrow().as_slice(), [Action::RestoreTune(_)]));
    assert!(rx.try_recv().is_err());
}

#[test]
fn recording_filters_honor_an_include_and_finish_capture_after_it_is_removed() {
    let (state, rx) = imaging_receiver();
    let log = Rc::new(RefCell::new(Vec::new()));
    let interpret = recording_interpreter(&state, &log);
    request_transfer(&state, &rx);
    {
        let mut recorder = state.auto_recorder.borrow_mut();
        recorder.filters.protocols.clear();
        recorder
            .filters
            .overrides
            .insert(sdr_sat::METEOR_M2_3_NORAD_ID, true);
    }
    finish_wefax_handoff(&state, Ok(())).expect("included pass");
    assert!(!state.satellite_tune_pending());
    assert!(advance(&state, 30).is_empty());
    state.auto_recorder.borrow_mut().filters.overrides.clear();
    for elapsed in [600, 601] {
        dispatch_start(&state, advance(&state, elapsed), &*interpret);
    }
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::RestoreSatelliteTune(14_230_000.0))
    ));
    finish_restore(&state);
    assert!(matches!(
        log.borrow().as_slice(),
        [Action::SaveLrptPass { .. }, Action::RestoreTune(_)]
    ));
    assert!(!state.satellite_owns_receiver());
}

#[test]
fn wefax_return_holds_the_receiver_until_confirmation_or_source_loss() {
    for stopped in [false, true] {
        let (state, rx) = imaging_receiver();
        let log = Rc::new(RefCell::new(Vec::new()));
        let interpret = recording_interpreter(&state, &log);
        request_transfer(&state, &rx);
        finish_wefax_handoff(&state, Ok(())).expect("accepted pass");
        assert!(state.satellite_blocks_tuning());
        assert!(advance(&state, 30).is_empty());
        for action in advance(&state, 600).into_iter().chain(advance(&state, 601)) {
            interpret(action);
        }
        assert!(matches!(
            rx.try_recv(),
            Ok(UiToDsp::RestoreSatelliteTune(14_230_000.0))
        ));
        assert!(state.satellite_tune_pending() && state.satellite_blocks_tuning());
        assert!(matches!(
            log.borrow().as_slice(),
            [Action::SaveLrptPass { .. }]
        ));
        if stopped {
            state.is_running.set(false);
            interrupt_on_stop(&state, None);
        } else {
            finish_restore(&state);
        }
        assert!(!state.satellite_owns_receiver());
        assert_eq!(state.wefax_enabled.get(), !stopped);
        finish_restore(&state);
        assert!(matches!(
            log.borrow().as_slice(),
            [
                Action::SaveLrptPass { .. },
                Action::RestoreTune(SavedTune {
                    freq_hz: 14_230_000.0,
                    ..
                })
            ]
        ));
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn wefax_stop_before_lrpt_setup_never_saves_the_previous_canvas() {
    let (state, rx) = imaging_receiver();
    let log = Rc::new(RefCell::new(Vec::new()));
    let _interpret = recording_interpreter(&state, &log);
    state
        .lrpt_image
        .push_line(64, &[77; sdr_lrpt::image::IMAGE_WIDTH]);
    request_transfer(&state, &rx);
    finish_wefax_handoff(&state, Ok(())).expect("accepted tune");
    state.is_running.set(false);
    interrupt_on_stop(&state, None);
    assert!(matches!(log.borrow().as_slice(), [Action::RestoreTune(_)]));
    assert!(!state.satellite_owns_receiver());
}

#[test]
fn wefax_stop_mid_pass_restores_once_and_retires_late_actions_after_restart() {
    let (state, rx) = imaging_receiver();
    let log = Rc::new(RefCell::new(Vec::new()));
    let interpret = recording_interpreter(&state, &log);
    request_transfer(&state, &rx);
    finish_wefax_handoff(&state, Ok(())).expect("tune accepted");
    assert!(state.satellite_owns_receiver() && !state.wefax_present.get());
    assert!(advance(&state, 30).is_empty());
    state.is_running.set(false);
    state
        .lrpt_image
        .push_line(64, &[79; sdr_lrpt::image::IMAGE_WIDTH]);
    interrupt_on_stop(&state, state.lrpt_image.take_for_export());
    assert_eq!(state.lrpt_image.channel_apids(), [0_u16; 0]);
    assert!(!state.wefax_enabled.get() && !state.satellite_owns_receiver());
    interrupt_on_stop(&state, None);
    state.is_running.set(true);
    state.center_frequency.set(100_100_000.0);
    for elapsed in [31, 600, 601] {
        assert!(advance(&state, elapsed).is_empty());
    }
    interpret(Action::RestoreTune(default_tune()));
    assert!(matches!(
        log.borrow().as_slice(),
        [
            Action::SaveLrptPass { stopped_image: Some(image), .. },
            Action::RestoreTune(SavedTune {
                freq_hz: 14_230_000.0,
                mode: DemodMode::Usb,
                bandwidth_hz: 3_100,
                vfo_offset_hz: -1_250.0,
                ..
            })
        ] if image.snapshot_channel(64).is_some_and(|channel| channel.pixels[0] == 79)
    ));
    assert!(rx.try_recv().is_err());
}

#[test]
fn wefax_stop_while_waiting_ignores_late_tune_result() {
    let (state, rx) = imaging_receiver();
    request_transfer(&state, &rx);
    state.is_running.set(false);
    interrupt_on_stop(&state, None);
    assert!(finish_wefax_handoff(&state, Ok(())).is_ok());
    assert!(!state.satellite_owns_receiver());
    assert!(advance(&state, 1).is_empty());
    assert!(rx.try_recv().is_err());
}

#[test]
fn wefax_manual_stop_after_tune_restores_without_starting_or_saving() {
    let (state, rx) = imaging_receiver();
    state.wefax_enabled.set(false);
    state.wefax_catcher.borrow_mut().release_tune();
    let log = Rc::new(RefCell::new(Vec::new()));
    let interpret: Rc<dyn Fn(Action)> = {
        let log = Rc::clone(&log);
        Rc::new(move |action| log.borrow_mut().push(action))
    };
    state
        .recorder_action_interpreter
        .replace(Some(Rc::downgrade(&interpret)));
    request_transfer(&state, &rx);
    state.is_running.set(false);
    finish_wefax_handoff(&state, Ok(())).expect("accepted before stop");
    interrupt_on_stop(&state, None);
    assert!(matches!(
        log.borrow().as_slice(),
        [Action::RestoreTune(SavedTune {
            freq_hz: 14_230_000.0,
            ..
        })]
    ));
    assert!(!state.satellite_owns_receiver());
    assert!(advance(&state, 1).is_empty());
    assert!(rx.try_recv().is_err());
}

#[test]
fn wefax_rapid_restart_does_not_replay_a_cancelled_recording_batch() {
    let (state, rx) = imaging_receiver();
    let mut actions = advance(&state, 0);
    actions.push(Action::StartAutoAudioRecord("cancelled.wav".into()));
    let interpret: Rc<dyn Fn(Action)> = {
        let state = Rc::clone(&state);
        Rc::new(move |action| {
            let Action::RestoreTune(saved) = action else {
                unreachable!("cancelled batch unexpectedly started: {action:?}");
            };
            restore_pass(&state, saved, |tune| {
                state.dispatch_tune(tune.freq_hz);
            });
        })
    };
    state
        .recorder_action_interpreter
        .replace(Some(Rc::downgrade(&interpret)));
    dispatch_start(&state, actions, &*interpret);
    state.request_playback(false);
    state.request_playback(true);
    finish_wefax_handoff(&state, Ok(())).expect("tune before stop");
    assert!(!state.is_running.get());
    interrupt_on_stop(&state, None);
    state.finish_source_stop();
    assert!(matches!(
        rx.try_iter().collect::<Vec<_>>().as_slice(),
        [
            UiToDsp::TrySatelliteTune(_),
            UiToDsp::Stop,
            UiToDsp::Tune {
                freq_hz: 14_230_000.0,
                ..
            },
            UiToDsp::Start
        ]
    ));
    assert!(state.is_running.get() && !state.satellite_owns_receiver());
    assert!(advance(&state, 1).is_empty());
}

#[test]
fn wefax_rapid_restart_waits_for_the_active_pass_restore() {
    let (state, rx) = imaging_receiver();
    let interpret: Rc<dyn Fn(Action)> = {
        let state = Rc::clone(&state);
        Rc::new(move |action| match action {
            Action::StartAutoRecord { .. } => wefax::begin_satellite_pass(&state),
            Action::RestoreTune(saved) => restore_pass(&state, saved, |tune| {
                state.dispatch_tune(tune.freq_hz);
                state.dispatch_vfo_offset(tune.vfo_offset_hz);
            }),
            _ => {}
        })
    };
    state
        .recorder_action_interpreter
        .replace(Some(Rc::downgrade(&interpret)));
    request_transfer(&state, &rx);
    finish_wefax_handoff(&state, Ok(())).expect("pass started");
    state.request_playback(false);
    state.request_playback(true);
    assert!(state.stop_pending() && !state.is_running.get());
    interrupt_on_stop(&state, None);
    state.finish_source_stop();
    assert!(matches!(
        rx.try_iter().collect::<Vec<_>>().as_slice(),
        [
            UiToDsp::Stop,
            UiToDsp::Tune {
                freq_hz: 14_230_000.0,
                ..
            },
            UiToDsp::SetVfoOffset(-1_250.0),
            UiToDsp::Start
        ]
    ));
    assert!(state.is_running.get());
    assert!(advance(&state, 600).is_empty());
}

#[test]
fn wefax_second_stop_cancels_a_queued_restart_and_deferred_acars_pass() {
    let (state, rx) = imaging_receiver();
    state.pending_aos_actions.replace(Some(advance(&state, 0)));
    state.request_playback(false);
    state.request_playback(true);
    state.request_playback(false);
    interrupt_on_stop(&state, None);
    state.finish_source_stop();
    assert!(!state.stop_pending() && !state.is_running.get());
    assert!(state.pending_aos_actions.borrow().is_none());
    assert!(advance(&state, 1).is_empty());
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::Stop)));
    assert!(rx.try_recv().is_err());
}

#[test]
#[allow(clippy::unwrap_used)]
fn pass_log_empty_interrupted_lrpt_retires_only_matching_recording_marker_once() {
    use crate::pass_log::tests::{arm, read};
    use crate::sidebar::satellites_recorder::PassOutput;
    gtk4::glib::MainContext::new()
        .with_thread_default(|| {
            for matching in [true, false] {
                let (state, _rx) = imaging_receiver();
                let tmp = tempfile::tempdir().unwrap();
                let dir = tmp.path().join("pass");
                assert!(!advance(&state, 0).is_empty());
                arm(&state.pass_log, PassOutput::LrptDir(dir.clone()), None);
                wefax::begin_satellite_pass(&state);
                let mut key = scheduled_lrpt_pass(&state).unwrap();
                assert_eq!(key, (sdr_sat::METEOR_M2_3_NORAD_ID, test_time()));
                if !matching {
                    key.1 += jiff::SignedDuration::from_secs(600);
                }
                state.lrpt_recording_pass.replace(Some(key));
                assert!(advance(&state, 30).is_empty());
                state.is_running.set(false);
                interrupt_on_stop(&state, None);
                interrupt_on_stop(&state, None);
                let text = read(&state.pass_log, tmp.path(), 1);
                assert!(
                    text.contains("LRPT — interrupted, 0 channel lines decoded, no PNGs saved")
                );
                assert!(!dir.exists());
                assert_eq!(
                    *state.lrpt_recording_pass.borrow(),
                    (!matching).then_some(key)
                );
                assert_eq!(state.is_recording(), !matching);
                assert!(advance(&state, 600).is_empty());
            }
        })
        .unwrap();
}

#[test]
fn stop_during_finalization_leaves_lrpt_marker_for_pending_save() {
    let (state, _rx) = imaging_receiver();
    assert!(!advance(&state, 0).is_empty());
    wefax::begin_satellite_pass(&state);
    let pass = scheduled_lrpt_pass(&state);
    state.lrpt_recording_pass.replace(pass);
    assert!(!advance(&state, 600).is_empty());
    interrupt_on_stop(&state, None);
    assert!(pass.is_some());
    assert_eq!(*state.lrpt_recording_pass.borrow(), pass);
}
