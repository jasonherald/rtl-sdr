//! Drive a scheduled pass through the GTK recorder action interpreter.
#![allow(clippy::unwrap_used)]
use super::*;
use crate::lrpt_viewer::recording::handle_pass_event;
use sdr_core::messages::DspToUi;
use sdr_lrpt::image::IMAGE_WIDTH;
use sdr_radio::lrpt_image::LrptImage;
use sidebar::satellites_recorder::Action;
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
