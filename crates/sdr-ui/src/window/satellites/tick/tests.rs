#![allow(clippy::unwrap_used)]
use super::*;
use crate::pass_log::tests::{read, redirect};
use crate::sidebar::satellites_recorder::{
    Action, State, default_tune, synthetic_meteor_m2_3, test_time,
};
use crate::window::satellites::{interrupt_on_stop, reject_attempt};
use std::sync::{Arc, mpsc};

fn fixture(interpret: impl Fn(&AppState, Action) + 'static) -> (TickDeps, mpsc::Receiver<UiToDsp>) {
    adw::init().unwrap();
    let (tx, rx) = mpsc::channel();
    let config = Arc::new(sdr_config::ConfigManager::in_memory(&serde_json::json!({})));
    let state = AppState::new_shared(tx, config.clone());
    let target = state.clone();
    let panels = sidebar::build_panels();
    let (_, spectrum) = spectrum::build_spectrum_view(state.ui_tx.clone());
    let deps = TickDeps {
        panel_weak: panels.satellites.downgrade(),
        state,
        displayed: Rc::default(),
        recompute: Rc::new(|| {}),
        interpret: Rc::new(move |action| interpret(&target, action)),
        spectrum: Rc::new(spectrum),
        config,
        watched: Rc::default(),
        bandwidth_row: panels.radio.bandwidth_row,
        scanner_switch: panels.scanner.master_switch,
        squelch_enabled_row: panels.radio.squelch_enabled_row,
        auto_squelch_row: panels.radio.auto_squelch_row,
        squelch_level_row: panels.radio.squelch_level_row,
        ctcss_row: panels.radio.ctcss_row,
        fm_if_nr_row: panels.radio.fm_if_nr_row,
        deemphasis_row: panels.radio.deemphasis_row,
        notch_enabled_row: panels.radio.notch_enabled_row,
        doppler_switch: panels.satellites.doppler_switch,
    };
    (deps, rx)
}

fn start_actions(state: &AppState) -> Vec<Action> {
    let now = test_time();
    let pass = synthetic_meteor_m2_3(now, 0, 60, 44.0);
    assert!(!state.pass_log.in_progress());
    state
        .auto_recorder
        .borrow_mut()
        .tick(now, &[pass], true, false, 25.0, default_tune())
}

fn start(deps: &TickDeps, acars: bool) {
    deps.state.acars_enabled.set(acars);
    dispatch_recorder_actions(deps, start_actions(&deps.state));
}

#[test]
fn pass_log_aborts_when_acars_disengage_cannot_reach_the_dsp() {
    glib::MainContext::new()
        .with_thread_default(|| {
            let (tx, rx) = mpsc::channel();
            drop(rx);
            let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
            let state = AppState::new_shared(tx, Arc::new(config));
            state.acars_enabled.set(true);
            let actions = start_actions(&state);
            let tmp = tempfile::tempdir().unwrap();
            state.pass_log.arm(state.auto_recorder.borrow().state());
            redirect(&state.pass_log, tmp.path());
            defer_for_acars(&state, actions);
            assert!(!state.recorder_waiting());
            assert!(state.pending_aos_actions.borrow().is_none());
            assert!(!state.acars_was_engaged_pre_pass.get());
            assert!(state.acars_enabled.get());
            assert!(matches!(
                state.auto_recorder.borrow().state(),
                State::Interrupted { .. }
            ));
            let text = read(&state.pass_log, tmp.path(), 1);
            assert!(text.contains("LRPT — aborted, ACARS disengage request failed"));
            assert!(!state.is_recording());
        })
        .unwrap();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_pass_log_arms_before_dispatch_without_acars() {
    let dispatched = Rc::new(RefCell::new(Vec::new()));
    let seen = dispatched.clone();
    let (deps, rx) = fixture(move |state, action| {
        assert!(
            state.pass_log.in_progress(),
            "arm before interpreting any action"
        );
        seen.borrow_mut().push(action);
    });
    let tmp = tempfile::tempdir().unwrap();
    start(&deps, false);
    let state = &deps.state;
    assert!(matches!(
        dispatched.borrow().as_slice(),
        [Action::StartAutoRecord { .. }, Action::Toast { .. }]
    ));
    assert!(state.pending_aos_actions.borrow().is_none());
    assert!(!state.acars_was_engaged_pre_pass.get());
    assert!(rx.try_recv().is_err());
    redirect(&state.pass_log, tmp.path());
    reject_attempt(state, "start rejected");
    let text = read(&state.pass_log, tmp.path(), 1);
    assert!(text.contains("METEOR-M2 3 44° LRPT — aborted, start rejected"));
    assert!(!state.is_recording());
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_pass_log_arms_before_acars_deferral_and_logs_stop_once() {
    let (deps, rx) = fixture(|_, _| unreachable!("ACARS must release the receiver first"));
    let tmp = tempfile::tempdir().unwrap();
    start(&deps, true);
    let state = &deps.state;
    assert!(state.pass_log.in_progress());
    assert!(state.acars_was_engaged_pre_pass.get());
    assert!(matches!(
        state.pending_aos_actions.borrow().as_deref(),
        Some([Action::StartAutoRecord { .. }, Action::Toast { .. }])
    ));
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetAcarsEnabled(false))));
    redirect(&state.pass_log, tmp.path());
    interrupt_on_stop(state, None);
    interrupt_on_stop(state, None);
    let text = read(&state.pass_log, tmp.path(), 1);
    assert!(text.contains("METEOR-M2 3 44° LRPT — aborted, receiver handoff cancelled"));
    assert!(state.pending_aos_actions.borrow().is_none());
    assert!(!state.acars_was_engaged_pre_pass.get());
    assert!(matches!(
        state.auto_recorder.borrow().state(),
        State::Interrupted { .. }
    ));
    assert!(!state.is_recording());
    assert!(rx.try_recv().is_err());
}
