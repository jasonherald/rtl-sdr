use super::*;
use crate::sidebar::build_wefax_panel;
use sdr_radio::wefax_image::{WefaxImage, WefaxSnapshot};
use std::rc::Rc;
use std::time::{Duration, Instant};

const MAX_RECENT: i32 = 5;

const WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(1);

#[test]
fn wefax_capture_history_shows_the_time_and_reserved_suffix() {
    let (title, subtitle) = capture_labels("wefax-2026-09-27-041340-1.png", (1809, 888));
    assert_eq!(title, "04:13:40-1");
    assert_eq!(subtitle, "2026-09-27 · 1809 × 888");
    assert_eq!(
        capture_labels("chart & map.png", (20, 2)).0,
        "chart & map.png"
    );
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_wefax_preview_tracks_corrections_and_disappears_when_drained() {
    adw::init().expect("GTK display");
    let panel = build_wefax_panel();
    let captures = &panel.handles.captures;
    let input = WefaxImage::new().handle();
    captures.refresh(&input);
    assert!(captures.picture.paintable().is_none());
    input.write_line(0, 2, &[20, 40]);
    captures.refresh(&input);
    assert_eq!(captures.progress.text(), "1 line");
    let first = captures.picture.paintable().expect("live preview");
    captures.refresh(&input);
    assert_eq!(captures.picture.paintable().as_ref(), Some(&first));
    input.write_line(0, 2, &[60, 80]);
    captures.refresh(&input);
    assert_ne!(captures.picture.paintable().as_ref(), Some(&first));
    input.write_line(1, 2, &[100, 200]);
    captures.refresh(&input);
    assert_eq!(captures.progress.text(), "2 lines");
    let completed = input
        .take_completed()
        .expect("reader leaves the handle intact");
    assert_eq!(completed.pixels, [60, 80, 100, 200]);
    captures.refresh(&input);
    assert!(captures.picture.paintable().is_none());
    input.write_line(0, 3, &[1, 2, 3]);
    captures.refresh(&input);
    assert_eq!(captures.thumbnail.borrow().dimensions(), (3, 1));
    input.clear();
    captures.refresh(&input);
    assert!(captures.picture.paintable().is_none());
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_wefax_preview_continues_while_the_viewer_is_paused() {
    adw::init().expect("GTK display");
    let panel = build_wefax_panel();
    let captures = &panel.handles.captures;
    let input = WefaxImage::new().handle();
    let viewer = crate::wefax_viewer::WefaxImageView::new();
    input.write_line(0, 2, &[20, 40]);
    viewer.update_from_handle(&input);
    captures.refresh(&input);
    let first = captures.picture.paintable().expect("first line");
    viewer.set_paused(true);
    input.write_line(1, 2, &[100, 200]);
    viewer.update_from_handle(&input);
    captures.refresh(&input);
    assert_eq!(viewer.drawing_area().content_height(), 1);
    assert_eq!(captures.progress.text(), "2 lines");
    assert_ne!(captures.picture.paintable().expect("second line"), first);
    viewer.set_paused(false);
    assert_eq!(viewer.drawing_area().content_height(), 2);
}

fn wait_for(description: &str, ready: impl Fn() -> bool) {
    let context = glib::MainContext::ref_thread_default();
    let deadline = Instant::now() + WAIT_TIMEOUT;
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {description}"
        );
        if !context.iteration(false) {
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}

fn save_and_wait(saves: &ChartSaves, pixels: Vec<u8>, success: bool) {
    let chart = WefaxSnapshot {
        width: 2,
        height: 1,
        pixels,
    };
    let result = Rc::new(std::cell::Cell::new(None));
    let done = Rc::clone(&result);
    saves.save(chart, move |outcome| done.set(Some(outcome.is_ok())));
    wait_for("chart save", || result.get().is_some());
    assert_eq!(result.get(), Some(success));
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_wefax_capture_history_uses_final_paths_and_bounds_the_session() {
    adw::init().expect("GTK display");
    let dir = tempfile::tempdir().expect("capture directory");
    let filename = dir.path().join("chart & map.png");
    let saves = ChartSaves::new(move || filename.clone());
    let panel = build_wefax_panel();
    let overlay = adw::ToastOverlay::new();
    panel.handles.connect_history(&saves, &overlay);
    let captures = &panel.handles.captures;
    save_and_wait(&saves, vec![], false);
    assert!(captures.rows.row_at_index(0).is_none());
    assert!(!captures.recent.get_visible());
    for _ in 0..=MAX_RECENT {
        save_and_wait(&saves, vec![120, 240], true);
    }
    assert!(captures.recent.get_visible());
    for i in 0..MAX_RECENT {
        let row = captures
            .rows
            .row_at_index(i)
            .and_downcast::<adw::ActionRow>()
            .expect("capture row");
        let name = format!("chart & map-{}.png", MAX_RECENT - i);
        assert_eq!(row.title(), name);
        assert_eq!(row.subtitle().as_deref(), Some("2 × 1"));
        assert_eq!(
            row.tooltip_text().as_deref(),
            dir.path().join(name).to_str()
        );
        assert!(row.is_activatable());
    }
    assert!(captures.rows.row_at_index(MAX_RECENT).is_none());
    assert!(dir.path().join("chart & map.png").is_file());
    let next = build_wefax_panel();
    assert!(next.handles.captures.rows.row_at_index(0).is_none());
}

fn descendant<T: IsA<gtk4::Widget>>(
    widget: &gtk4::Widget,
    matches: &impl Fn(&T) -> bool,
) -> Option<T> {
    if let Some(found) = widget.downcast_ref::<T>()
        && matches(found)
    {
        return Some(found.clone());
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        if let Some(found) = descendant(&widget, matches) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

fn contains_open_error(widget: &gtk4::Widget) -> bool {
    descendant(widget, &|label: &gtk4::Label| {
        label.text().starts_with("Could not open chart.")
    })
    .is_some()
}

fn zoom_toggle(window: &gtk4::Widget) -> gtk4::ToggleButton {
    descendant(window, &|b: &gtk4::ToggleButton| {
        b.label().as_deref() == Some("Actual size")
    })
    .expect("zoom toggle")
}

fn assert_saved_window(window: &gtk4::Widget) {
    let picture = descendant(window, &|_: &gtk4::Picture| true).expect("saved chart picture");
    let texture = picture
        .paintable()
        .and_downcast::<gdk::Texture>()
        .expect("decoded PNG");
    assert_eq!((texture.width(), texture.height()), (2, 1));
    let mut pixels = [0; 8];
    texture.download(&mut pixels, 8);
    assert_eq!(pixels, [80, 80, 80, 255, 200, 200, 200, 255]);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_wefax_saved_window_fits_and_scrolls_a_full_chart() {
    adw::init().expect("GTK display");
    let chart = WefaxSnapshot {
        width: 1809,
        height: 888,
        pixels: vec![80; 1809 * 888],
    };
    let mut image = Thumbnail::new(chart.width, 1809);
    image.append(&chart);
    let texture = image.texture(888).expect("full-size texture");
    let parent = gtk4::Window::new();
    let window = saved_window::build("Boston.png", &texture, &parent);
    window.present();
    let scrolled = descendant(window.upcast_ref(), &|_: &gtk4::ScrolledWindow| true)
        .expect("chart scroll area");
    let horizontal = scrolled.hadjustment();
    let fits = || horizontal.page_size() > 0.0 && horizontal.upper() <= horizontal.page_size();
    wait_for("initial fit", fits);
    let actual = zoom_toggle(window.upcast_ref());
    actual.set_active(true);
    wait_for("full chart width", || {
        horizontal.upper() >= f64::from(chart.width)
    });
    assert!(horizontal.upper() > horizontal.page_size());
    actual.set_active(false);
    wait_for("return to fit", fits);
    window.close();
    parent.close();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_wefax_history_opens_the_reserved_png_independently_of_its_path() {
    adw::init().expect("GTK display");
    let dir = tempfile::tempdir().expect("capture directory");
    let path = dir.path().join("chart.png");
    let saves = ChartSaves::new(move || path.clone());
    save_and_wait(&saves, vec![5, 10], true);
    let panel = build_wefax_panel();
    let overlay = adw::ToastOverlay::new();
    let parent = gtk4::Window::builder().child(&panel.widget).build();
    parent.present();
    panel.handles.connect_history(&saves, &overlay);
    // The model replays the first capture even if the panel was connected later.
    assert!(panel.handles.captures.recent.get_visible());
    save_and_wait(&saves, vec![80, 200], true);
    let row = panel
        .handles
        .captures
        .rows
        .row_at_index(0)
        .and_downcast::<adw::ActionRow>()
        .expect("latest capture");
    adw::prelude::ActionRowExt::activate(&row);
    let viewer = || {
        gtk4::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk4::Window>().ok())
            .find(|w| {
                w.transient_for().as_ref() == Some(&parent)
                    && w.title().as_deref() == Some("chart-1.png")
            })
    };
    wait_for("saved PNG viewer", || {
        viewer().is_some() || contains_open_error(overlay.upcast_ref())
    });
    let window = viewer().expect("independent saved chart window");
    std::fs::rename(dir.path().join("chart.png"), dir.path().join("chart-1.png"))
        .expect("replace original file");
    assert_saved_window(window.upcast_ref());
    window.close();
    adw::prelude::ActionRowExt::activate(&row);
    wait_for("replacement error", || {
        contains_open_error(overlay.upcast_ref())
    });
    assert!(viewer().is_none());
    parent.close();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_wefax_history_reports_a_missing_png_when_activated() {
    adw::init().expect("GTK display");
    let dir = tempfile::tempdir().expect("capture directory");
    let panel = build_wefax_panel();
    let overlay = adw::ToastOverlay::new();
    let captures = &panel.handles.captures;
    let path = dir.path().join("missing.png");
    let saves = ChartSaves::new(move || path.clone());
    panel.handles.connect_history(&saves, &overlay);
    save_and_wait(&saves, vec![15, 30], true);
    dir.close().expect("remove saved PNG");
    let row = captures
        .rows
        .row_at_index(0)
        .and_downcast::<adw::ActionRow>()
        .expect("saved chart");
    assert!(!contains_open_error(overlay.upcast_ref()));
    adw::prelude::ActionRowExt::activate(&row);
    wait_for("open failure toast", || {
        contains_open_error(overlay.upcast_ref())
    });
}
