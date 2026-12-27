use super::*;
use crate::pass_log::tests::{read, redirect};
use crate::sidebar::satellites_recorder::State;

fn check_cancelled_pass(cancel: impl FnOnce(&AppState, mpsc::Receiver<UiToDsp>, Vec<Action>)) {
    gtk4::glib::MainContext::new()
        .with_thread_default(|| {
            let dir = tempfile::tempdir().expect("private pass log");
            let (state, rx) = imaging_receiver();
            let actions = advance(&state, 0);
            assert!(matches!(
                actions.first(),
                Some(Action::StartAutoRecord { .. })
            ));
            state.pass_log.arm(state.auto_recorder.borrow().state());
            redirect(&state.pass_log, dir.path());
            state.acars_was_engaged_pre_pass.set(true);

            cancel(&state, rx, actions);

            assert!(matches!(
                *state.satellite_handoff.borrow(),
                SatelliteHandoff::Idle
            ));
            assert!(!state.acars_was_engaged_pre_pass.get());
            assert!(matches!(
                state.auto_recorder.borrow().state(),
                State::Interrupted { .. }
            ));
            assert!(advance(&state, 1).is_empty());
            assert!(advance(&state, 600).is_empty());
            let text = read(&state.pass_log, dir.path(), 1);
            assert!(
                text.contains("LRPT — aborted, receiver handoff cancelled"),
                "{text}"
            );
        })
        .expect("private main context");
}

#[test]
fn closed_dsp_channel_retires_the_attempt_without_discarding_wefax() {
    check_cancelled_pass(|state, rx, actions| {
        drop(rx);
        dispatch_start(state, actions, &|_| unreachable!("tune was never sent"));
        assert!(state.wefax_present.get());
        assert!(matches!(
            state.wefax_catcher.borrow().state(),
            CatcherState::Imaging { .. }
        ));
    });
}

#[test]
fn missing_interpreter_after_confirmed_tune_stops_playback() {
    check_cancelled_pass(|state, rx, actions| {
        let interpreter: Rc<dyn Fn(Action)> = Rc::new(|_| unreachable!("recorder gone"));
        state
            .recorder_action_interpreter
            .replace(Some(Rc::downgrade(&interpreter)));
        dispatch_start(state, actions, &*interpreter);
        assert!(matches!(rx.try_recv(), Ok(UiToDsp::TrySatelliteTune(_))));
        drop(interpreter);

        let error = finish_wefax_handoff(state, Ok(())).expect_err("recorder unavailable");
        assert_eq!(error, "Satellite recorder is unavailable");
        assert!(state.stop_pending() && !state.is_running.get());
        assert!(matches!(rx.try_recv(), Ok(UiToDsp::Stop)));
        // Never re-engage ACARS on a stopping receiver.
        assert!(rx.try_recv().is_err());
    });
}

#[test]
fn stop_before_queued_start_rejects_the_entire_batch() {
    check_cancelled_pass(|state, rx, actions| {
        state.request_playback(false);
        assert!(state.stop_pending());
        dispatch_start(state, actions, &|_| unreachable!("stop preceded dispatch"));
        assert!(matches!(rx.try_recv(), Ok(UiToDsp::Stop)));
        assert!(rx.try_recv().is_err());
    });
}
