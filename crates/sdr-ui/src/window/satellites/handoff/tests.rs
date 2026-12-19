use super::*;
use crate::sidebar::satellites_recorder::{default_tune, synthetic_meteor_m2_3, test_time};
use crate::sidebar::wefax_catcher::CatcherState;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, mpsc};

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
fn wefax_rejected_tune_preserves_imaging_and_never_finalizes_the_attempt() {
    let (state, rx) = imaging_receiver();
    request_transfer(&state, &rx);
    assert!(finish_wefax_handoff(&state, Err("rejected".into())).is_err());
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

#[test]
fn wefax_stop_mid_pass_restores_once_and_retires_late_actions_after_restart() {
    let (state, rx) = imaging_receiver();
    let log = Rc::new(RefCell::new(Vec::new()));
    let interpret: Rc<dyn Fn(Action)> = {
        let state = Rc::clone(&state);
        let log = Rc::clone(&log);
        Rc::new(move |action| match action {
            Action::StartAutoRecord { .. } => wefax::begin_satellite_pass(&state),
            Action::RestoreTune(saved) => restore_pass(&state, saved, |tune| {
                assert!(state.satellite_owns_receiver());
                log.borrow_mut().push(Action::RestoreTune(tune));
            }),
            Action::SaveLrptPass(_) => log.borrow_mut().push(action),
            _ => {}
        })
    };
    state
        .recorder_action_interpreter
        .replace(Some(Rc::downgrade(&interpret)));
    request_transfer(&state, &rx);
    finish_wefax_handoff(&state, Ok(())).expect("tune accepted");
    assert!(state.satellite_owns_receiver() && !state.wefax_present.get());
    assert!(advance(&state, 30).is_empty());
    state.is_running.set(false);
    interrupt_on_stop(&state);
    assert!(!state.wefax_enabled.get() && !state.satellite_owns_receiver());
    interrupt_on_stop(&state);
    state.is_running.set(true);
    state.center_frequency.set(100_100_000.0);
    for elapsed in [31, 600, 601] {
        assert!(advance(&state, elapsed).is_empty());
    }
    interpret(Action::RestoreTune(default_tune()));
    assert!(matches!(
        log.borrow().as_slice(),
        [
            Action::SaveLrptPass(_),
            Action::RestoreTune(SavedTune {
                freq_hz: 14_230_000.0,
                mode: DemodMode::Usb,
                bandwidth_hz: 3_100,
                vfo_offset_hz: -1_250.0,
                ..
            })
        ]
    ));
    assert!(rx.try_recv().is_err());
}

#[test]
fn wefax_stop_while_waiting_ignores_late_tune_result() {
    let (state, rx) = imaging_receiver();
    request_transfer(&state, &rx);
    state.is_running.set(false);
    interrupt_on_stop(&state);
    assert!(finish_wefax_handoff(&state, Ok(())).is_ok());
    assert!(!state.satellite_owns_receiver());
    assert!(advance(&state, 1).is_empty());
    assert!(rx.try_recv().is_err());
}
