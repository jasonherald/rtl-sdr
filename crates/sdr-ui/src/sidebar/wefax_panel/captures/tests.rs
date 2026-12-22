use super::*;
use crate::sidebar::build_wefax_panel;
use sdr_radio::wefax_image::{WefaxImage, WefaxSnapshot};
use std::time::{Duration, Instant};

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
    for _ in 0..=MAX_RECENT {
        save_and_wait(&saves, vec![120, 240], true);
    }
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

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_wefax_history_orders_late_thumbnails_by_publication() {
    adw::init().expect("GTK display");
    let panel = build_wefax_panel();
    let captures = &panel.handles.captures;
    // #5 arrives between visible entries, #7 evicts #2, then #1 is too old.
    for sequence in [2, 4, 6, 3, 5, 7, 1] {
        let row = adw::ActionRow::builder()
            .title(format!("{sequence}.png"))
            .build();
        captures.insert_row(sequence, &row);
    }
    for (index, expected) in (0..MAX_RECENT).zip([7, 6, 5, 4, 3]) {
        let row = captures
            .rows
            .row_at_index(index)
            .and_downcast::<adw::ActionRow>()
            .expect("saved chart");
        assert_eq!(row.title(), format!("{expected}.png"));
    }
    assert!(captures.rows.row_at_index(MAX_RECENT).is_none());
}

fn contains_open_error(widget: &gtk4::Widget) -> bool {
    if let Some(label) = widget.downcast_ref::<gtk4::Label>()
        && label.text().starts_with("Could not open chart.")
    {
        return true;
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        if contains_open_error(&widget) {
            return true;
        }
        child = widget.next_sibling();
    }
    false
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
