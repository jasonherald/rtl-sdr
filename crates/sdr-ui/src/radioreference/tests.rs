//! Exercise the dialog with synthetic results and no account or network.
use super::*;
use sdr_radioreference::RrTag;
use std::{cell::Cell, fs};

fn frequency(hz: u64, category: &str, agency: &str) -> RrFrequency {
    RrFrequency {
        id: hz.to_string(),
        freq_hz: hz,
        mode: "FMN".into(),
        tone: None,
        description: "Dispatch".into(),
        alpha_tag: agency.into(),
        tags: vec![RrTag {
            id: 1,
            description: category.into(),
        }],
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn bookmark_browser_validates_zip_and_filters_the_current_results() {
    adw::init().expect("GTK display");
    let dir = tempfile::tempdir().expect("temporary directory");
    let (_dialog, content) = dialog_shell();
    let (zip, search) = add_search(&content);
    let browser = Browser::new(
        &content,
        BookmarkStore::open(dir.path().join("bookmarks.json")),
    );
    browser.connect_filters();
    Rc::clone(&browser).connect_search(&zip, &search);
    zip.set_text("12x45");
    search.emit_clicked();
    assert!(browser.status.text().contains("5-digit ZIP"));
    assert!(search.is_sensitive() && !browser.spinner.is_visible());

    let fire = frequency(150_000_000, "Fire", "North");
    let police = frequency(150_012_500, "Police", "South");
    browser.show_results(Ok(("Test".into(), vec![fire, police.clone()])));
    assert!(browser.results_box.is_visible());
    let shown = |n| browser.freq_list.row_at_index(n).expect("row").is_visible();
    browser.category.dropdown.set_selected(1);
    assert!(shown(0) && !shown(1));
    browser.agency.dropdown.set_selected(2);
    assert!(!shown(0) && !shown(1));
    browser.category.dropdown.set_selected(0);
    assert!(!shown(0) && shown(1));
    browser.show_results(Ok(("Next".into(), vec![police])));
    assert!(shown(0) && browser.freq_list.row_at_index(1).is_none());
    assert!(!browser.import_button.is_sensitive());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn bookmark_import_button_only_notifies_the_panel_after_a_successful_retry() {
    adw::init().expect("GTK display");
    let dir = tempfile::tempdir().expect("temporary directory");
    let parent = dir.path().join("offline");
    let path = parent.join("bookmarks.json");
    let store = BookmarkStore::open(path.clone());
    fs::write(&parent, "blocked").expect("block directory");
    let window = adw::Window::new();
    window.present();
    let count = Rc::new(Cell::new(0));
    let notified = Rc::clone(&count);
    let (dialog, browser) =
        build_dialog(Rc::clone(&store), move || notified.set(notified.get() + 1));
    dialog.present(Some(&window));

    let station = frequency(150_000_000, "Fire", "North");
    browser.show_results(Ok(("Test".into(), vec![station])));
    browser.rows.borrow()[0].borrow_mut().selected = true;
    frequency_list::update_import_count(&browser.import_button, &browser.rows.borrow());
    browser.import_button.emit_clicked();
    assert_eq!(count.get(), 0);
    assert!(browser.status.text().contains("Import failed"));
    assert!(browser.import_button.is_sensitive());
    assert_eq!(window.visible_dialog().as_ref(), Some(&dialog));
    assert!(browser.rows.borrow()[0].borrow().selected);
    assert!(store.borrow().is_empty());

    fs::remove_file(parent).expect("restore storage");
    browser.import_button.emit_clicked();
    assert_eq!(count.get(), 1);
    assert_eq!(store.borrow()[0].rr_category.as_deref(), Some("Fire"));
    assert_eq!(BookmarkStore::open(path).borrow().len(), 1);
    wait_for_close(&window);
    window.close();
}

fn wait_for_close(window: &adw::Window) {
    use std::time::{Duration, Instant};
    let context = glib::MainContext::ref_thread_default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while window.visible_dialog().is_some() {
        assert!(Instant::now() < deadline, "import dialog still open");
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
