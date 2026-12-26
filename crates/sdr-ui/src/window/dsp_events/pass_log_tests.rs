#![allow(clippy::unwrap_used)]
use super::{DspEventCtx, DspToUi, adw, handle_dsp_message, sidebar, test_support};
use crate::pass_log::tests::{arm, read, redirect};
use sidebar::satellites_recorder::{
    Action, PassOutput, State, default_tune, synthetic_meteor_m2_3, test_time,
};
use std::rc::Rc;

fn pending_pass(root: &std::path::Path) -> DspEventCtx {
    adw::init().unwrap();
    let (tune, _rx) = test_support::receiver();
    let ctx = test_support::dispatcher(tune, &sidebar::build_panels());
    let state = &ctx.state;
    let now = test_time();
    let pass = synthetic_meteor_m2_3(now, 0, 60, 44.0);
    let actions =
        state
            .auto_recorder
            .borrow_mut()
            .tick(now, &[pass], true, false, 25.0, default_tune());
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
    ctx
}

fn assert_aborted(ctx: &DspEventCtx, root: &std::path::Path, reason: &str) {
    let state = &ctx.state;
    assert!(matches!(
        state.auto_recorder.borrow().state(),
        State::Interrupted { .. }
    ));
    assert!(state.pending_aos_actions.borrow().is_none());
    assert!(!state.acars_pending.get());
    assert!(!state.acars_was_engaged_pre_pass.get());
    let text = read(&state.pass_log, root, 1);
    assert!(text.contains(&format!("LRPT — aborted, {reason}")));
    assert!(!state.is_recording());
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_failed_acars_disengage_aborts_pass_log_without_a_phantom_save() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = pending_pass(tmp.path());
    let err = sdr_core::acars_airband_lock::AcarsEnableError::SourceRetuneFailed("test".into());
    handle_dsp_message(DspToUi::AcarsEnabledChanged(Err(err)), &ctx);
    assert!(ctx.state.acars_enabled.get());
    assert_aborted(&ctx, tmp.path(), "ACARS disengage failed");
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_acars_ack_after_interpreter_loss_aborts_pass_log_once() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = pending_pass(tmp.path());
    let interpreter: Rc<dyn Fn(Action)> =
        Rc::new(|_| unreachable!("cannot replay the retired batch"));
    ctx.state
        .recorder_action_interpreter
        .replace(Some(Rc::downgrade(&interpreter)));
    drop(interpreter);
    handle_dsp_message(DspToUi::AcarsEnabledChanged(Ok(false)), &ctx);
    assert!(!ctx.state.acars_enabled.get());
    assert_aborted(&ctx, tmp.path(), "recorder unavailable");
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
