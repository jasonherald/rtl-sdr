use super::*;
use crate::viewer::ViewerError;
use crate::wefax_viewer::{ChartSaves, open_wefax_viewer_if_needed};
use crate::window::quit::tray_quit_action;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn state_saving_to(path: PathBuf) -> Rc<AppState> {
    let (tx, _) = mpsc::channel();
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let mut state = AppState::new_shared(tx, std::sync::Arc::new(config));
    Rc::get_mut(&mut state).unwrap().wefax_saves = ChartSaves::new(move || path.clone());
    state
}

fn wait_for(context: &glib::MainContext, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for GTK");
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Finish on the DSP side before the UI sees the final line. Check the
/// queued event and the worker separately, including the failure callback.
fn deliver_chart(context: &glib::MainContext, state: &AppState) -> Result<PathBuf, ViewerError> {
    let (tx, rx) = mpsc::channel();
    let handle = state.wefax_image.handle();
    std::thread::spawn(move || {
        handle.write_line(0, 2, &[12, 34]);
        handle.write_line(1, 2, &[56, 78]);
        tx.send(DspToUi::WefaxImageComplete(
            handle.take_completed().unwrap(),
        ))
        .unwrap();
    })
    .join()
    .unwrap();
    assert!(!state.wefax_enabled.get());
    assert!(state.wefax_image.handle().snapshot().is_none());
    assert!(state.is_recording(), "manual completion is still queued");
    assert!(!state.wefax_saves.in_progress());
    let image = rx
        .try_iter()
        .find_map(|msg| match msg {
            DspToUi::WefaxImageComplete(image) => Some(image),
            _ => None,
        })
        .expect("completed WEFAX chart");
    let result = Rc::new(RefCell::new(None));
    let report = Rc::clone(&result);
    let saves = state.wefax_saves.clone();
    on_wefax_image_complete(state, image, move |outcome, _| {
        report.replace(Some((saves.in_progress(), outcome)));
    });
    assert!(!state.wefax_image.has_unsaved_chart());
    assert!(state.wefax_saves.in_progress());
    assert!(state.is_recording(), "auto-save is running");
    wait_for(context, || result.borrow().is_some());
    assert!(!state.is_recording());
    let (pending, outcome) = result.take().unwrap();
    assert!(!pending, "callback ran before the save guard was released");
    outcome
}

fn check_chart(path: &Path) {
    let mut file = std::fs::File::open(path).unwrap();
    let mut png = gtk4::cairo::ImageSurface::create_from_png(&mut file).unwrap();
    assert_eq!((png.width(), png.height()), (2, 2));
    let pixels: Vec<_> = png
        .data()
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| u32::from_ne_bytes(*p) & 0xff)
        .collect();
    assert_eq!(pixels, [12, 34, 56, 78]);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_wefax_retry_saves_the_received_pixels_after_a_retune() {
    adw::init().expect("GTK display");
    let context = glib::MainContext::ref_thread_default();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("retry.png");
    let state = state_saving_to(path.clone());
    let overlay = adw::ToastOverlay::new();
    let panel = crate::sidebar::build_wefax_panel();
    panel.handles.connect_history(&state.wefax_saves, &overlay);
    let chart = std::sync::Arc::new(sdr_radio::wefax_image::WefaxSnapshot {
        width: 2,
        height: 2,
        pixels: vec![12, 34, 56, 78],
    });
    let failed = || Err(ViewerError::InvalidBuffer("simulated save failure".into()));
    wefax_save::report(
        &overlay.downgrade(),
        &state.wefax_saves,
        chart.clone(),
        failed(),
    );
    let first = state.wefax_saves.retry_toast().expect("first retry");
    let dismissed = Rc::new(Cell::new(false));
    let flag = dismissed.clone();
    first.connect_dismissed(move |_| flag.set(true));
    wefax_save::report(&overlay.downgrade(), &state.wefax_saves, chart, failed());
    assert!(dismissed.get());
    let toast = state.wefax_saves.retry_toast().expect("replacement retry");
    assert_eq!(toast.button_label().as_deref(), Some("Retry save"));
    assert!(!has_capture(&panel, "retry.png"));
    state.wefax_image.handle().write_line(0, 2, &[99, 99]);
    toast.emit_by_name::<()>("button-clicked", &[]);
    assert!(state.wefax_saves.in_progress());
    wait_for(&context, || !state.wefax_saves.in_progress());
    check_chart(&path);
    assert!(has_capture(&panel, "retry.png"));
}

fn has_capture(panel: &crate::sidebar::WefaxPanel, name: &str) -> bool {
    find_widget(panel.widget.upcast_ref(), &|row: &adw::ActionRow| {
        row.title() == name
    })
    .is_some()
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_wefax_preview_reopens_the_viewer_with_rows_already_received() {
    adw::init().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let state = state_saving_to(tmp.path().join("unused.png"));
    let parent = gtk4::Window::new();
    let provider: Rc<dyn Fn() -> Option<gtk4::Window>> = Rc::new(move || Some(parent.clone()));
    let handle = state.wefax_image.handle();
    for line in 0..2 {
        handle.write_line(line, 2, &[12, 34]);
        open_wefax_viewer_if_needed(&provider, &state);
        let view = state.wefax_viewer.borrow().clone().unwrap();
        assert_eq!(
            view.drawing_area().content_height(),
            i32::try_from(line + 1).unwrap()
        );
        let viewer = state
            .wefax_viewer_window
            .borrow()
            .as_ref()
            .unwrap()
            .upgrade()
            .unwrap();
        viewer.close();
        assert!(state.wefax_viewer.borrow().is_none());
    }
}

#[test]
fn wefax_completion_saves_and_reports_the_reserved_path() {
    let context = glib::MainContext::new();
    context
        .with_thread_default(|| {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("chart.png");
            std::fs::write(&path, b"prior").unwrap();
            let state = state_saving_to(path.clone());
            let saved = deliver_chart(&context, &state).unwrap();
            assert_eq!(saved, tmp.path().join("chart-1.png"));
            assert_eq!(std::fs::read(path).unwrap(), b"prior");
            check_chart(&saved);
        })
        .unwrap();
}

#[test]
fn wefax_failed_async_save_reports_error_and_releases_quit_guard() {
    let context = glib::MainContext::new();
    context
        .with_thread_default(|| {
            let tmp = tempfile::tempdir().unwrap();
            let file = tmp.path().join("file");
            std::fs::write(&file, b"prior").unwrap();
            let state = state_saving_to(file.join("chart.png"));
            assert!(matches!(deliver_chart(&context, &state),
            Err(ViewerError::Io { op: "create_dir_all", path, .. }) if path == file));
            assert_eq!(std::fs::read(file).unwrap(), b"prior");
        })
        .unwrap();
}

fn find_widget<T: IsA<gtk4::Widget>>(
    root: &gtk4::Widget,
    matches: &impl Fn(&T) -> bool,
) -> Option<T> {
    if let Ok(widget) = root.clone().downcast::<T>()
        && matches(&widget)
    {
        return Some(widget);
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(found) = find_widget(&widget, matches) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

fn cancel_tray_quit(parent: &gtk4::Window, action: &gtk4::gio::SimpleAction) {
    action.activate(None);
    let dialog = gtk4::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
        .find(|d| d.transient_for().as_ref() == Some(parent))
        .expect("tray Quit should present a warning during export");
    assert!(dialog.is_visible() && dialog.is_modal());
    assert!(dialog.body().contains("leave an image unsaved"));
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    assert_eq!(dialog.close_response(), "cancel");
    dialog.response("cancel");
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_wefax_export_reports_reserved_filename_and_protects_tray_quit() {
    adw::init().unwrap();
    let context = glib::MainContext::default();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("chart.png");
    let state = state_saving_to(path.clone());
    let panel = crate::sidebar::build_wefax_panel();
    panel
        .handles
        .connect_history(&state.wefax_saves, &adw::ToastOverlay::new());
    let parent = gtk4::Window::new();
    let owner = parent.clone();
    let provider: Rc<dyn Fn() -> Option<gtk4::Window>> = Rc::new(move || Some(owner.clone()));
    open_wefax_viewer_if_needed(&provider, &state);
    let viewer = state
        .wefax_viewer_window
        .borrow()
        .as_ref()
        .unwrap()
        .upgrade()
        .unwrap();
    let button = find_widget(viewer.upcast_ref(), &|b: &gtk4::Button| {
        b.icon_name().as_deref() == Some("document-save-symbolic")
    })
    .expect("Export PNG button");
    let quit = Rc::new(Cell::new(false));
    let flag = Rc::clone(&quit);
    let action = tray_quit_action(&state, &parent, move || flag.set(true));
    assert_eq!(deliver_chart(&context, &state).unwrap(), path);
    button.emit_clicked();
    assert!(state.wefax_saves.in_progress() && !button.is_sensitive());
    cancel_tray_quit(&parent, &action);
    assert!(!quit.get());
    let manual = tmp.path().join("chart-1.png");
    let title = format!("Saved {}", manual.display());
    wait_for(&context, || {
        button.is_sensitive()
            && find_widget(viewer.upcast_ref(), &|label: &gtk4::Label| {
                label.text() == title
            })
            .is_some()
    });
    assert!(!state.is_recording());
    check_chart(&manual);
    assert!(has_capture(&panel, "chart.png") && has_capture(&panel, "chart-1.png"));
    action.activate(None);
    assert!(quit.get());
    viewer.close();
    parent.close();
}
