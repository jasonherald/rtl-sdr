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
            handle_pass_event(&state, DspToUi::SourceStopped(queued), |image| {
                assert!(image.is_some());
            });
            state.lrpt_image.push_line(65, &[99; IMAGE_WIDTH]);
            handle_pass_event(&state, DspToUi::LrptPassFinalized(None), |_| unreachable!());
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
    let blocker = dir.path().join("blocked");
    let path = blocker.join("pass");
    std::fs::write(&blocker, b"blocker").unwrap();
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
    std::fs::remove_file(&blocker).unwrap();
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

#[test]
fn lrpt_finalized_before_stop_cannot_save_twice_or_steal_the_next_image() {
    glib::MainContext::new()
        .with_thread_default(|| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("pass");
            let (state, _rx) = state();
            finish(&state, path.clone(), false, &Overlay::new(), None);
            handle_pass_event(
                &state,
                DspToUi::LrptPassFinalized(Some(single())),
                |_| unreachable!(),
            );
            let next = LrptImage::new();
            next.push_line(65, &[91; IMAGE_WIDTH]);
            handle_pass_event(&state, DspToUi::SourceStopped(Some(next)), |image| {
                assert_eq!(image.unwrap().channel_apids(), vec![65]);
            });
            assert_eq!(state.lrpt_saves.running.get(), 1);
            assert!(state.lrpt_saves.waiting.borrow().is_empty());
            wait(&state);
            crate::test_util::assert_png_file(&path.join("apid64.png"));
            assert!(!path.join("apid65.png").exists());
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
            assert!(!state.is_recording());
        })
        .unwrap();
}

#[test]
fn lrpt_disconnect_resolves_queued_pass_using_stopped_or_live_rows() {
    glib::MainContext::new()
        .with_thread_default(|| {
            for stopped in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("pass");
                let (state, rx) = state();
                finish(&state, path.clone(), false, &Overlay::new(), None);
                assert!(matches!(rx.try_recv(), Ok(UiToDsp::FinalizeLrptPass)));
                if stopped {
                    handle_pass_event(&state, DspToUi::SourceStopped(Some(single())), drop);
                }
                state.lrpt_image.push_line(65, &[88; IMAGE_WIDTH]);
                drop(rx);
                disconnected(&state);
                wait(&state);
                assert!(!state.is_recording());
                assert_eq!(path.join("apid64.png").exists(), stopped);
                assert_eq!(path.join("apid65.png").exists(), !stopped);
                assert_eq!(state.lrpt_image.snapshot_channel(65).is_some(), stopped);
            }
        })
        .unwrap();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_disconnect_matches_pending_pass_to_the_actual_canvas() {
    adw::init().unwrap();
    for next_started in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("first");
        let (state, rx) = state();
        let window = open(&state);
        state.lrpt_image.push_line(64, &[73; IMAGE_WIDTH]);
        let view = state.lrpt_viewer.borrow().clone().unwrap();
        view.drain_new_lines();
        finish(&state, path.clone(), false, &Overlay::new(), None);
        assert!(state.lrpt_saves.awaiting_finalization());
        let next = (59_051, jiff::Timestamp::now());
        state.lrpt_recording_pass.replace(Some(next));
        if next_started {
            state.lrpt_image.clear();
            state.lrpt_image.push_line(65, &[88; IMAGE_WIDTH]);
        }
        drop(rx);
        disconnected(&state);
        wait(&state);
        assert_eq!(path.join("apid64.png").exists(), !next_started);
        assert!(!path.join("apid65.png").exists());
        assert_eq!(
            state.lrpt_image.snapshot_channel(65).is_some(),
            next_started
        );
        assert_eq!(*state.lrpt_recording_pass.borrow(), Some(next));
        assert!(!state.lrpt_saves.in_progress());
        view.drain_new_lines();
        assert_eq!(view.active_apid(), next_started.then_some(65));
        window.close();
    }
}

#[test]
fn lrpt_unrelated_event_leaves_finalization_pending() {
    glib::MainContext::new()
        .with_thread_default(|| {
            let (state, _rx) = state();
            let dir = tempfile::tempdir().unwrap();
            finish(
                &state,
                dir.path().join("pass"),
                false,
                &Overlay::new(),
                None,
            );
            handle_pass_event(&state, DspToUi::SatelliteTuneRestored, |_| unreachable!());
            assert!(state.lrpt_saves.awaiting_finalization());
            disconnected(&state);
            assert!(!state.is_recording());
        })
        .unwrap();
}

#[test]
fn lrpt_failed_command_waits_for_buffered_dsp_payloads() {
    glib::MainContext::new()
        .with_thread_default(|| {
            for stopped in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("pass");
                let (state, rx) = state();
                drop(rx);
                finish(&state, path.clone(), false, &Overlay::new(), None);
                assert!(state.lrpt_saves.awaiting_finalization());
                let event = if stopped {
                    DspToUi::SourceStopped(Some(single()))
                } else {
                    DspToUi::LrptPassFinalized(Some(single()))
                };
                handle_pass_event(&state, event, drop);
                disconnected(&state);
                wait(&state);
                crate::test_util::assert_png_file(&path.join("apid64.png"));
                assert!(!state.is_recording());
                assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
            }
        })
        .unwrap();
}

#[test]
fn lrpt_save_requested_after_event_drain_uses_live_canvas_immediately() {
    glib::MainContext::new()
        .with_thread_default(|| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("pass");
            let (state, rx) = state();
            drop(rx);
            disconnected(&state);
            state.lrpt_image.push_line(64, &[73; IMAGE_WIDTH]);
            finish(&state, path.clone(), false, &Overlay::new(), None);
            wait(&state);
            assert!(!state.is_recording());
            crate::test_util::assert_png_file(&path.join("apid64.png"));
        })
        .unwrap();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_manual_and_staged_pngs_match_the_received_channels() {
    adw::init().unwrap();
    let (state, _rx) = state();
    let _window = open(&state);
    let view = state.lrpt_viewer.borrow().clone().unwrap();
    let recipe = crate::lrpt_viewer::COMPOSITE_CATALOG[0];
    for (id, grey) in [
        (recipe.r_apid, 11),
        (recipe.g_apid, 22),
        (recipe.b_apid, 33),
    ] {
        state.lrpt_image.push_line(id, &[grey; IMAGE_WIDTH]);
    }
    view.drain_new_lines();
    let dir = tempfile::tempdir().unwrap();
    let manual = dir.path().join("new/manual.png");
    assert!(view.set_composite(recipe));
    view.export_png(&manual).unwrap();
    let pass = dir.path().join("pass");
    let image = state.lrpt_image.take_for_export().unwrap();
    finish(&state, pass.clone(), true, &Overlay::new(), Some(image));
    wait(&state);
    let composite = pass.join("composite-Natural-colour-(123).png");
    let channel = pass.join(format!("apid{}.png", recipe.b_apid));
    for (path, rgb) in [
        (manual, 0x000b_1621),
        (composite, 0x000b_1621),
        (channel, 0x0021_2121),
    ] {
        let mut file = std::fs::File::open(path).unwrap();
        let mut png = gtk4::cairo::ImageSurface::create_from_png(&mut file).unwrap();
        assert_eq!(usize::try_from(png.width()).unwrap(), IMAGE_WIDTH);
        assert_eq!(png.height(), 1);
        assert!(
            png.data()
                .unwrap()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| u32::from_ne_bytes(*p) & 0x00ff_ffff == rgb)
        );
    }
}
