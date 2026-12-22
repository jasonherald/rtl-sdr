use super::*;
use crate::sidebar::build_wefax_panel;
use sdr_radio::wefax_image::{WefaxImage, WefaxSnapshot};
use std::time::{Duration, Instant};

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

fn save_and_wait(saves: &ChartSaves, pixels: Vec<u8>, success: bool) {
    let chart = WefaxSnapshot {
        width: 2,
        height: 1,
        pixels,
    };
    let context = glib::MainContext::ref_thread_default();
    let result = Rc::new(std::cell::Cell::new(None));
    let done = Rc::clone(&result);
    saves.save(chart, move |outcome| done.set(Some(outcome.is_ok())));
    let deadline = Instant::now() + Duration::from_secs(5);
    while result.get().is_none() {
        assert!(Instant::now() < deadline, "timed out saving test chart");
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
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
