#![allow(clippy::unwrap_used)]
use super::*;
use crate::lrpt_viewer::open_lrpt_viewer_if_needed;
use sdr_lrpt::image::IMAGE_WIDTH;
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

fn state() -> (Rc<AppState>, mpsc::Receiver<UiToDsp>) {
    let (tx, rx) = mpsc::channel();
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let state = AppState::new_shared(tx, std::sync::Arc::new(config));
    state
        .lrpt_recording_pass
        .replace(Some((57_166, jiff::Timestamp::UNIX_EPOCH)));
    (state, rx)
}

fn open(state: &Rc<AppState>) -> adw::Window {
    let parent = gtk4::Window::new();
    let provider: Rc<dyn Fn() -> Option<gtk4::Window>> = Rc::new(move || Some(parent.clone()));
    open_lrpt_viewer_if_needed(&provider, state);
    state
        .lrpt_viewer_window
        .borrow()
        .as_ref()
        .unwrap()
        .upgrade()
        .unwrap()
}

fn wait(state: &AppState) {
    let context = glib::MainContext::ref_thread_default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.lrpt_saves.running.get() > 0 {
        assert!(Instant::now() < deadline, "PNG worker timed out");
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn single() -> LrptImage {
    let image = LrptImage::new();
    image.push_line(64, &[73; IMAGE_WIDTH]);
    image
}

#[test]
fn lrpt_scheduled_export_uses_the_detached_stop_event_once() {
    glib::MainContext::new()
        .with_thread_default(|| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("pass");
            let (state, rx) = state();
            state.lrpt_image.push_line(64, &[73; IMAGE_WIDTH]);
            let queued = state.lrpt_image.take_for_export();
            finish(&state, path.clone(), false, &Overlay::new(), None);
            assert!(matches!(rx.try_recv(), Ok(UiToDsp::FinalizeLrptPass)));
            assert!(state.is_recording());
            state.lrpt_saves.remember_stop(queued.as_ref());
            drop(queued);
            state.lrpt_image.push_line(65, &[99; IMAGE_WIDTH]);
            finalized(&state, None);
            wait(&state);
            assert!(!state.is_recording());
            crate::test_util::assert_png_file(&path.join("apid64.png"));
            assert!(!path.join("apid65.png").exists());
            assert_eq!(state.lrpt_image.snapshot_channel(65).unwrap().lines, 1);
        })
        .unwrap();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_failed_directory_recovers_original_pass_after_next_aos() {
    adw::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("blocked");
    std::fs::write(&path, b"blocker").unwrap();
    let (state, _rx) = state();
    let window = open(&state);
    finish(&state, path.clone(), false, &Overlay::new(), Some(single()));
    wait(&state);
    assert!(state.is_recording() && state.lrpt_saves.has_failed());
    assert!(state.lrpt_viewer.borrow().is_some());
    window.close();
    let next = open(&state);
    state
        .lrpt_recording_pass
        .replace(Some((59_051, jiff::Timestamp::now())));
    state.lrpt_image.push_line(68, &[222; IMAGE_WIDTH]);
    let banner = state.lrpt_viewer.borrow().as_ref().unwrap().retry.clone();
    assert!(banner.is_revealed());
    std::fs::remove_file(&path).unwrap();
    banner.emit_by_name::<()>("button-clicked", &[]);
    wait(&state);
    assert!(!state.lrpt_saves.has_failed() && !banner.is_revealed());
    assert!(state.is_recording() && state.lrpt_viewer.borrow().is_some());
    crate::test_util::assert_png_file(&path.join("apid64.png"));
    assert!(!path.join("apid68.png").exists());
    assert_eq!(
        state.lrpt_image.snapshot_channel(68).unwrap().pixels[0],
        222
    );
    next.close();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_old_writer_cannot_close_a_reused_or_reopened_viewer() {
    adw::init().unwrap();
    for reopen in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old");
        let (state, _rx) = state();
        let window = open(&state);
        finish(&state, path.clone(), false, &Overlay::new(), Some(single()));
        if reopen {
            window.close();
        } else {
            state
                .lrpt_recording_pass
                .replace(Some((59_051, jiff::Timestamp::now())));
        }
        let next = open(&state);
        wait(&state);
        assert!(state.lrpt_viewer.borrow().is_some());
        assert_eq!(state.is_recording(), !reopen);
        crate::test_util::assert_png_file(&path.join("apid64.png"));
        next.close();
    }
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_ordinary_save_or_empty_pass_closes_its_own_viewer() {
    adw::init().unwrap();
    for image in [None, Some(single())] {
        let (state, _rx) = state();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pass");
        let _window = open(&state);
        finish(&state, path.clone(), false, &Overlay::new(), None);
        let populated = image.is_some();
        finalized(&state, image);
        wait(&state);
        assert_eq!(path.exists(), populated);
        assert!(!state.is_recording());
        assert!(state.lrpt_viewer.borrow().is_none());
    }
}

#[test]
fn lrpt_retry_queue_limits_retained_passes_and_warns_before_eviction() {
    let saves = LrptSaves::default();
    for i in 0..=MAX_FAILED_PASSES {
        let job = Job::new(format!("pass-{i}").into(), single(), false, 57_166);
        let message = saves.retry_later(job, &Overlay::new(), "test failure");
        assert_eq!(
            message.contains("Discarded oldest unsaved pass pass-0"),
            i == MAX_FAILED_PASSES
        );
    }
    assert_eq!(saves.failed.borrow().len(), MAX_FAILED_PASSES);
    assert!(saves.in_progress());
    assert_eq!(
        saves.failed.borrow().front().unwrap().0.dir,
        PathBuf::from("pass-1")
    );
}
