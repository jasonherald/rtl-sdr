//! Exercise the production line router, close handler and asynchronous LOS writer.
use super::*;
use crate::apt_viewer::{AptImageView, open_apt_viewer_if_needed, start_apt_pass};
use crate::window::satellites::on_save_apt_png;
use sdr_dsp::apt::{AptLine, LINE_PIXELS};
use sdr_radio::apt_image::{AptImage, BrightnessMode};
use std::path::Path;
use std::time::{Duration, Instant};

const SAVE_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(1);

fn new_state() -> Rc<AppState> {
    let (tx, _) = std::sync::mpsc::channel();
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    AppState::new_shared(tx, std::sync::Arc::new(config))
}

fn line(seed: u8) -> AptLine {
    let mut line = AptLine {
        sync_quality: 0.95,
        ..AptLine::default()
    };
    for ((pixel, sample), offset) in line
        .pixels
        .iter_mut()
        .zip(&mut line.raw_samples)
        .zip((0..=u8::MAX).cycle())
    {
        *pixel = seed.wrapping_add(offset);
        *sample = f32::from(*pixel);
    }
    line
}

fn assert_chart(path: &Path, seeds: &[u8]) {
    assert_oriented_chart(path, seeds, false);
}

fn assert_oriented_chart(path: &Path, seeds: &[u8], rotate: bool) {
    let mut expected = AptImage::with_capacity(Instant::now(), seeds.len());
    for &seed in seeds {
        expected.push_line(&line(seed), Instant::now());
    }
    let mut gray = expected.finalize_grayscale(BrightnessMode::default());
    if rotate {
        sdr_radio::apt_image::rotate_180_per_channel(&mut gray, seeds.len());
    }
    let mut file = std::fs::File::open(path).unwrap();
    let mut png = gtk4::cairo::ImageSurface::create_from_png(&mut file).unwrap();
    assert_eq!(usize::try_from(png.width()).unwrap(), LINE_PIXELS);
    assert_eq!(usize::try_from(png.height()).unwrap(), seeds.len());
    let data = png.data().unwrap();
    assert!(
        data.as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| pixel[0])
            .eq(gray)
    );
}

fn open(state: &Rc<AppState>) -> AptImageView {
    let parent = gtk4::Window::new();
    let provider: Rc<dyn Fn() -> Option<gtk4::Window>> = Rc::new(move || Some(parent.clone()));
    open_apt_viewer_if_needed(&provider, state);
    state.apt_viewer.borrow().clone().unwrap()
}

fn close(state: &AppState) {
    let window = state
        .apt_viewer_window
        .borrow()
        .as_ref()
        .unwrap()
        .upgrade()
        .unwrap();
    window.close();
    assert!(state.apt_viewer.borrow().is_none());
    assert!(state.apt_viewer_window.borrow().is_none());
}

fn save(state: &Rc<AppState>, path: &Path) {
    on_save_apt_png(state, &glib::WeakRef::new(), path.to_owned());
    assert!(state.is_recording(), "tray quit must guard the pending PNG");
}

fn wait_for(done: impl Fn() -> bool) {
    let context = glib::MainContext::ref_thread_default();
    let deadline = Instant::now() + SAVE_TIMEOUT;
    while !done() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for APT export"
        );
        if !context.iteration(false) {
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}

#[test]
fn apt_pass_saves_without_ever_opening_a_viewer() {
    let context = glib::MainContext::new();
    context
        .with_thread_default(|| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("pass.png");
            let state = new_state();
            on_apt_line(&state, &line(100));
            start_apt_pass(&state, false);
            on_apt_line(&state, &line(10));
            on_apt_line(&state, &line(70));
            save(&state, &path);
            on_apt_line(&state, &line(170));
            wait_for(|| !state.is_recording());
            assert_chart(&path, &[10, 70]);
        })
        .unwrap();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_apt_closed_at_los_preserves_lines_and_next_pass_starts_empty() {
    adw::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first.png");
    let state = new_state();
    start_apt_pass(&state, false);
    open(&state);
    on_apt_line(&state, &line(12));
    close(&state);
    on_apt_line(&state, &line(75));
    save(&state, &path);
    wait_for(|| !state.is_recording());
    assert!(state.apt_viewer.borrow().is_none());
    assert_chart(&path, &[12, 75]);

    start_apt_pass(&state, false);
    assert_eq!(open(&state).n_lines(), 0);
    on_apt_line(&state, &line(98));
    let next = dir.path().join("second.png");
    save(&state, &next);
    // A delayed decoder row must not cancel auto-close.
    on_apt_line(&state, &line(99));
    wait_for(|| !state.is_recording());
    assert_chart(&next, &[98]);
    assert!(state.apt_viewer.borrow().is_none());
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_apt_reopen_restores_pass_and_orientation_without_duplicate_lines() {
    adw::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pass.png");
    let state = new_state();
    let view = open(&state);
    on_apt_line(&state, &line(150));
    start_apt_pass(&state, true);
    assert_eq!(view.n_lines(), 0);
    view.set_paused(true);
    on_apt_line(&state, &line(19));
    view.clear();
    close(&state);
    on_apt_line(&state, &line(81));
    let reopened = open(&state);
    assert!(reopened.rotate_180());
    assert_eq!(reopened.n_lines(), 2);
    on_apt_line(&state, &line(117));
    assert_eq!(reopened.n_lines(), 3);
    let manual = dir.path().join("manual.png");
    reopened
        .export_png_full(&manual, BrightnessMode::default(), false)
        .unwrap();
    assert_chart(&manual, &[19, 81, 117]);
    save(&state, &path);
    close(&state);
    assert_eq!(open(&state).n_lines(), 0);
    wait_for(|| !state.is_recording());
    assert_oriented_chart(&path, &[19, 81, 117], true);
    assert!(state.apt_viewer.borrow().is_some());
    close(&state);
    assert_eq!(open(&state).n_lines(), 0);
    close(&state);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_apt_failed_closed_export_remains_available_for_manual_retry() {
    adw::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let state = new_state();
    start_apt_pass(&state, true);
    on_apt_line(&state, &line(40));
    let path = dir.path().join("blocked/pass.png");
    let blocker = dir.path().join("blocked");
    std::fs::write(&blocker, b"not a directory").unwrap();
    save(&state, &path);
    wait_for(|| state.apt_recording.has_failed());
    assert!(state.is_recording());
    cancel_apt_close(&state);
    let view = open(&state);
    assert_eq!(view.n_lines(), 0);
    assert!(!view.rotate_180());
    on_apt_line(&state, &line(70));
    assert!(view.retry_banner().is_revealed());
    view.retry_banner()
        .emit_by_name::<()>("button-clicked", &[]);
    wait_for(|| state.apt_recording.has_failed());
    assert!(state.is_recording(), "a failed retry remains guarded");
    std::fs::remove_file(blocker).unwrap();
    // Another application restored a file at the destination between retries.
    std::fs::create_dir(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"recovered image").unwrap();
    view.retry_banner()
        .emit_by_name::<()>("button-clicked", &[]);
    wait_for(|| state.apt_recording.has_failed());
    assert_eq!(std::fs::read(&path).unwrap(), b"recovered image");
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        1
    );
    std::fs::rename(&path, dir.path().join("recovered.png")).unwrap();
    view.retry_banner()
        .emit_by_name::<()>("button-clicked", &[]);
    wait_for(|| !state.is_recording());
    assert!(!view.retry_banner().is_revealed());
    assert_oriented_chart(&path, &[40], true);
    let manual = dir.path().join("manual.png");
    view.export_png(&manual).unwrap();
    assert_chart(&manual, &[70]);
    assert!(!crate::window::quit::confirm_image_close(
        &state,
        &gtk4::gio::SimpleActionGroup::new()
    ));
    close(&state);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_apt_retry_keeps_the_earlier_pass_after_clear_and_a_new_aos() {
    adw::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pass.png");
    std::fs::create_dir(&path).unwrap();
    let state = new_state();
    start_apt_pass(&state, true);
    let view = open(&state);
    on_apt_line(&state, &line(27));
    view.clear();
    on_apt_line(&state, &line(59));
    save(&state, &path);
    // Start pass two before GTK can deliver the first worker's error.
    start_apt_pass(&state, false);
    on_apt_line(&state, &line(133));
    wait_for(|| view.retry_banner().is_revealed());
    assert_eq!(view.n_lines(), 1);
    assert!(!view.rotate_180());
    let next = dir.path().join("second.png");
    save(&state, &next);
    wait_for(|| state.apt_viewer.borrow().is_none());
    assert_chart(&next, &[133]);
    assert!(state.is_recording(), "the first image still needs a retry");

    let view = open(&state);
    assert_eq!(view.n_lines(), 0);
    assert!(view.retry_banner().is_revealed());
    std::fs::remove_dir(&path).unwrap();
    view.retry_banner()
        .emit_by_name::<()>("button-clicked", &[]);
    wait_for(|| !state.is_recording());
    assert_oriented_chart(&path, &[27, 59], true);
    close(&state);
}

fn cancel_apt_close(state: &Rc<AppState>) {
    use crate::window::quit::{confirm_image_close, tray_quit_action};
    let parent = gtk4::Window::new();
    let actions = gtk4::gio::SimpleActionGroup::new();
    let quit_called = Rc::new(std::cell::Cell::new(false));
    let flag = Rc::clone(&quit_called);
    actions.add_action(&tray_quit_action(state, &parent, move || flag.set(true)));
    assert!(confirm_image_close(state, &actions));
    let dialog = gtk4::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
        .find(|d| d.transient_for().as_ref() == Some(&parent))
        .expect("closing with a failed save should offer recovery");
    assert!(dialog.body().contains("Retry PNG"));
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    dialog.response("cancel");
    assert!(!quit_called.get());
    parent.destroy();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_apt_replay_during_export_starts_fresh_and_stays_open() {
    adw::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pass.png");
    let state = new_state();
    start_apt_pass(&state, true);
    let view = open(&state);
    on_apt_line(&state, &line(7));
    save(&state, &path);
    on_apt_line(&state, &line(25));
    assert_eq!(view.n_lines(), 1);
    assert!(view.rotate_180());
    assert!(view.shows_finished_pass());
    // The explicit viewer open action starts a fresh manual replay.
    assert_eq!(open(&state).n_lines(), 0);
    on_apt_line(&state, &line(37));
    wait_for(|| !state.is_recording());
    assert!(state.apt_viewer.borrow().is_some());
    assert!(!view.rotate_180());
    assert_eq!(view.n_lines(), 1);
    let manual = dir.path().join("manual.png");
    view.export_png(&manual).unwrap();
    assert_chart(&manual, &[37]);
    assert_oriented_chart(&path, &[7], true);
    close(&state);
}
