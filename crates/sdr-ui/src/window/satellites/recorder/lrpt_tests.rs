//! Drive a scheduled pass through the GTK recorder action interpreter.
#![allow(clippy::unwrap_used)]
use super::*;
use crate::lrpt_viewer::recording::handle_pass_event;
use crate::pass_log::tests::{arm, read};
use sdr_core::messages::DspToUi;
use sdr_lrpt::image::IMAGE_WIDTH;
use sdr_radio::lrpt_image::LrptImage;
use sidebar::satellites_recorder::{Action, PassOutput};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

fn recorder() -> (RecorderDeps, mpsc::Receiver<UiToDsp>) {
    let (tx, rx) = mpsc::channel();
    let config = Arc::new(sdr_config::ConfigManager::in_memory(&serde_json::json!({})));
    let state = AppState::new_shared(tx, Arc::clone(&config));
    state.lrpt_recording_pass.replace(Some((
        sdr_sat::METEOR_M2_3_NORAD_ID,
        jiff::Timestamp::UNIX_EPOCH,
    )));
    let deps = RecorderDeps {
        state,
        config,
        parent_provider: Rc::new(|| None),
        tune: Rc::new(|_, _, _| unreachable!()),
        set_playing: Rc::new(|_| unreachable!()),
        cache: None,
        toast_overlay: glib::WeakRef::new(),
        scanner_switch: gtk4::Switch::new(),
        radio: sidebar::build_radio_panel(),
        doppler_switch: adw::SwitchRow::new(),
        auto_record_composites_switch: adw::SwitchRow::new(),
    };
    (deps, rx)
}

fn wait_saved(state: &AppState, path: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let context = glib::MainContext::ref_thread_default();
    while state.is_recording() {
        assert!(Instant::now() < deadline, "LRPT worker timed out");
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    crate::test_util::assert_png_file(&path.join("apid64.png"));
}

fn image() -> LrptImage {
    let image = LrptImage::new();
    image.push_line(64, &[71; IMAGE_WIDTH]);
    image
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_recorder_waits_for_finalization_reply() {
    adw::init().unwrap();
    let (deps, rx) = recorder();
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("pass");
    arm(&deps.state.pass_log, PassOutput::LrptDir(dir.clone()), None);
    interpret_recorder_action(
        &deps,
        Action::SaveLrptPass {
            dir: dir.clone(),
            stopped_image: None,
        },
    );
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::FinalizeLrptPass)));
    assert!(deps.state.lrpt_saves.in_progress());
    assert!(!dir.exists());
    handle_pass_event(
        &deps.state,
        DspToUi::LrptPassFinalized(Some(image())),
        |_| unreachable!(),
    );
    wait_saved(&deps.state, &dir);
    let text = read(&deps.state.pass_log, root.path(), 1);
    assert!(text.contains("LRPT — armed, 1 channel line decoded, 1 PNG saved"));
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_recorder_uses_stopped_image_without_requesting_finalization() {
    adw::init().unwrap();
    let (deps, rx) = recorder();
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("pass");
    deps.state.lrpt_image.push_line(65, &[88; IMAGE_WIDTH]);
    interpret_recorder_action(
        &deps,
        Action::SaveLrptPass {
            dir: dir.clone(),
            stopped_image: Some(image()),
        },
    );
    assert!(rx.try_recv().is_err());
    wait_saved(&deps.state, &dir);
    assert!(!dir.join("apid65.png").exists());
    assert!(deps.state.lrpt_image.snapshot_channel(65).is_some());
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_recorder_saves_live_lines_if_command_send_fails() {
    adw::init().unwrap();
    let (deps, rx) = recorder();
    drop(rx);
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("pass");
    deps.state.lrpt_image.push_line(64, &[99; IMAGE_WIDTH]);
    interpret_recorder_action(
        &deps,
        Action::SaveLrptPass {
            dir: dir.clone(),
            stopped_image: None,
        },
    );
    assert!(deps.state.lrpt_saves.awaiting_finalization());
    crate::lrpt_viewer::recording::disconnected(&deps.state);
    wait_saved(&deps.state, &dir);
    assert_eq!(deps.state.lrpt_image.channel_apids(), [] as [u16; 0]);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_empty_recording_keeps_the_previous_manual_image_out_of_the_save() {
    const APID: u16 = 64;
    const GREY: u8 = 71;
    adw::init().unwrap();
    let (mut deps, rx) = recorder();
    deps.tune = Rc::new(|_, _, _| {});
    deps.set_playing = Rc::new(|_| {});
    let live = &deps.state.lrpt_image;
    live.push_line(APID, &[GREY; IMAGE_WIDTH]);
    live.retain_manual(&live.take_for_export().unwrap());
    let view = crate::lrpt_viewer::LrptImageView::new(live.clone());
    view.drain_new_lines();
    deps.state.lrpt_viewer.replace(Some(view.clone()));
    start_scheduled_pass(&deps, &rx);
    assert_eq!(view.known_apids(), [] as [u16; 0]);
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("empty");
    arm(&deps.state.pass_log, PassOutput::LrptDir(dir.clone()), None);
    interpret_recorder_action(
        &deps,
        Action::SaveLrptPass {
            dir: dir.clone(),
            stopped_image: None,
        },
    );
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::FinalizeLrptPass)));
    handle_pass_event(
        &deps.state,
        DspToUi::LrptPassFinalized(live.take_for_export()),
        |_| unreachable!(),
    );
    let text = read(&deps.state.pass_log, root.path(), 1);
    assert!(text.contains("LRPT — armed, 0 channel lines decoded, no PNGs saved"));
    assert!(!deps.state.is_recording());
    assert!(!dir.exists());
    view.drain_new_lines();
    let (apid, channel) = view.snapshot_active_channel().unwrap();
    assert_eq!((apid, channel.pixels[0]), (APID, GREY));
    view.shutdown();
}

fn start_scheduled_pass(deps: &RecorderDeps, rx: &mpsc::Receiver<UiToDsp>) {
    let sat = sdr_sat::KNOWN_SATELLITES
        .iter()
        .find(|s| s.norad_id == sdr_sat::METEOR_M2_3_NORAD_ID)
        .unwrap();
    aos_lrpt(
        deps,
        sat.norad_id,
        sat.downlink_hz,
        sat.demod_mode,
        sat.bandwidth_hz,
    );
    // Drain setup through the viewer attachment and VFO reset before LOS.
    let mut reset = false;
    for command in rx.try_iter() {
        if let UiToDsp::BeginLrptPass { image, from_wefax } = command {
            assert!(!from_wefax);
            image.begin_scheduled_pass();
            reset = true;
        }
    }
    assert!(reset);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_pass_log_empty_lrpt_stop_during_lead_in_releases_quit_guard() {
    use sidebar::satellites_recorder::{default_tune, synthetic_meteor_m2_3, test_time};

    adw::init().unwrap();
    let (mut deps, _rx) = recorder();
    deps.tune = Rc::new(|_, _, _| {});
    deps.set_playing = Rc::new(|_| {});
    let state = &deps.state;
    state.lrpt_recording_pass.take();
    let now = test_time();
    let pass = synthetic_meteor_m2_3(now, 5, 600, 44.0);
    let actions = state.auto_recorder.borrow_mut().tick(
        now,
        std::slice::from_ref(&pass),
        true,
        false,
        25.0,
        default_tune(),
    );
    let root = tempfile::tempdir().unwrap();
    arm(
        &state.pass_log,
        PassOutput::LrptDir(root.path().join("pass")),
        None,
    );
    for action in actions {
        interpret_recorder_action(&deps, action);
    }
    assert_eq!(
        *state.lrpt_recording_pass.borrow(),
        Some((sdr_sat::METEOR_M2_3_NORAD_ID, pass.start))
    );
    crate::window::satellites::interrupt_on_stop(state, None);
    assert!(read(&state.pass_log, root.path(), 1).contains("LRPT — interrupted"));
    assert!(!state.is_recording());
}
