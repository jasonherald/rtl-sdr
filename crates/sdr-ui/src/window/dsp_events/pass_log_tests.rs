#![allow(clippy::unwrap_used)]
use super::{DspEventCtx, DspToUi, adw, handle_dsp_message, sidebar, test_support};
use crate::messages::UiToDsp;
use crate::pass_log::tests::{arm, read, redirect};
use sidebar::satellites_recorder::{
    Action, PassOutput, State, default_tune, synthetic_meteor_m2_3, test_time,
};
use std::rc::Rc;

fn pending_pass(
    root: &std::path::Path,
    satellite: &str,
) -> (DspEventCtx, std::sync::mpsc::Receiver<UiToDsp>) {
    adw::init().unwrap();
    let (tune, rx) = test_support::receiver();
    let ctx = test_support::dispatcher(tune, &sidebar::build_panels());
    let state = &ctx.state;
    let now = test_time();
    let mut pass = synthetic_meteor_m2_3(now, 0, 60, 44.0);
    pass.satellite = satellite.into();
    let actions =
        state
            .auto_recorder
            .borrow_mut()
            .tick(now, &[pass], true, true, 25.0, default_tune());
    assert!(matches!(
        actions.first(),
        Some(Action::StartAutoRecord { .. })
    ));
    state.pending_aos_actions.replace(Some(actions));
    state.acars_enabled.set(true);
    state.acars_pending.set(true);
    state.acars_was_engaged_pre_pass.set(true);
    state.pass_log.arm(state.auto_recorder.borrow().state());
    redirect(&state.pass_log, root);
    assert!(state.is_recording());
    (ctx, rx)
}

fn assert_aborted(ctx: &DspEventCtx, root: &std::path::Path, outcome: &str) {
    let state = &ctx.state;
    assert!(matches!(
        state.auto_recorder.borrow().state(),
        State::Interrupted { .. }
    ));
    assert!(state.pending_aos_actions.borrow().is_none());
    assert!(!state.acars_pending.get());
    assert!(!state.acars_was_engaged_pre_pass.get());
    let text = read(&state.pass_log, root, 1);
    assert!(text.contains(outcome), "{text}");
    assert!(!state.is_recording());
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_failed_acars_disengage_aborts_pass_log_without_a_phantom_save() {
    let tmp = tempfile::tempdir().unwrap();
    let (ctx, _rx) = pending_pass(tmp.path(), "METEOR-M2 3");
    let err = sdr_core::acars_airband_lock::AcarsEnableError::SourceRetuneFailed("test".into());
    handle_dsp_message(DspToUi::AcarsEnabledChanged(Err(err)), &ctx);
    assert!(ctx.state.acars_enabled.get());
    assert_aborted(&ctx, tmp.path(), "LRPT — aborted, ACARS disengage failed");
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_acars_ack_after_interpreter_loss_aborts_pass_log_once() {
    let tmp = tempfile::tempdir().unwrap();
    let (ctx, _rx) = pending_pass(tmp.path(), "METEOR-M2 3");
    let interpreter: Rc<dyn Fn(Action)> =
        Rc::new(|_| unreachable!("cannot replay the retired batch"));
    ctx.state
        .recorder_action_interpreter
        .replace(Some(Rc::downgrade(&interpreter)));
    drop(interpreter);
    handle_dsp_message(DspToUi::AcarsEnabledChanged(Ok(false)), &ctx);
    assert!(!ctx.state.acars_enabled.get());
    assert_aborted(&ctx, tmp.path(), "LRPT — aborted, recorder unavailable");
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_recording_filters_cancel_queued_sstv_and_wav_and_resume_acars() {
    let tmp = tempfile::tempdir().unwrap();
    let (ctx, rx) = pending_pass(tmp.path(), "ISS (ZARYA)");
    let state = &ctx.state;
    state.is_running.set(true);
    assert!(matches!(
        state.pending_aos_actions.borrow().as_deref(),
        Some([
            Action::StartAutoRecord { .. },
            Action::StartAutoAudioRecord(_),
            ..
        ])
    ));
    let ran = Rc::new(std::cell::Cell::new(false));
    let interpreter: Rc<dyn Fn(Action)> = {
        let ran = Rc::clone(&ran);
        Rc::new(move |_| ran.set(true))
    };
    state
        .recorder_action_interpreter
        .replace(Some(Rc::downgrade(&interpreter)));

    handle_dsp_message(DspToUi::AcarsEnabledChanged(Ok(false)), &ctx);
    // The acknowledgement queues an idle callback. Exclude before it runs.
    state
        .auto_recorder
        .borrow_mut()
        .filters
        .overrides
        .insert(sdr_sat::ISS_NORAD_ID, false);
    let main = gtk4::glib::MainContext::ref_thread_default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while state.pending_aos_actions.borrow().is_some() {
        assert!(std::time::Instant::now() < deadline);
        main.iteration(false);
    }
    assert!(!ran.get());
    assert_aborted(
        &ctx,
        tmp.path(),
        "SSTV — aborted, excluded by recording filters",
    );
    assert_eq!(
        rx.try_iter()
            .filter(|m| matches!(m, UiToDsp::SetAcarsEnabled(true)))
            .count(),
        1
    );
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_pass_log_credits_the_audio_start_ack_after_the_image_save() {
    adw::init().unwrap();
    let (tune, _rx) = test_support::receiver();
    let ctx = test_support::dispatcher(tune, &sidebar::build_panels());
    let tmp = tempfile::tempdir().unwrap();
    let wav = tmp.path().join("pass.wav");
    std::fs::write(&wav, [0; 512]).unwrap();
    let log = &ctx.state.pass_log;
    arm(
        log,
        PassOutput::SstvDir(tmp.path().join("pass")),
        Some(wav.clone()),
    );
    log.audio_requested(&wav);
    log.take().unwrap().finish(1, 1, false);
    handle_dsp_message(DspToUi::AudioRecordingStarted(wav), &ctx);
    assert!(ctx.state.audio_recording_active.get());
    handle_dsp_message(DspToUi::AudioRecordingStopped, &ctx);
    let text = read(log, tmp.path(), 1);
    assert!(text.contains("SSTV — armed, 1 frame decoded, 1 PNG saved, WAV 512 bytes"));
    assert!(!ctx.state.is_recording());
}
