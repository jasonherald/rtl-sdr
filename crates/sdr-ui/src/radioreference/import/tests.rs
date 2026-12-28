use super::*;
use crate::radioreference::frequency_list::populate_frequencies;
use gtk4::prelude::*;
use sdr_radioreference::RrFrequency;
use sdr_types::DemodMode;
use std::fs;

fn frequency(id: &str, freq_hz: u64) -> RrFrequency {
    RrFrequency {
        id: id.into(),
        freq_hz,
        mode: "FMN".into(),
        tone: None,
        description: "Dispatch".into(),
        alpha_tag: "Fire".into(),
        tags: Vec::new(),
    }
}

fn choices(store: &BookmarkStore) -> Vec<Rc<RefCell<FrequencyRow>>> {
    populate_frequencies(
        &gtk4::ListBox::new(),
        &[frequency("1", 150_000_000), frequency("2", 150_012_500)],
        &store.borrow(),
        &gtk4::Button::new(),
        &gtk4::StringList::new(&[]),
        &gtk4::StringList::new(&[]),
    )
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn bookmark_import_after_failed_edit_preserves_session_and_retries_once() {
    libadwaita::init().expect("GTK display");
    let dir = tempfile::tempdir().expect("temporary directory");
    let parent = dir.path().join("offline");
    let path = parent.join("bookmarks.json");
    let store = BookmarkStore::open(path.clone());
    fs::write(&parent, "blocked").expect("block bookmark directory");
    let mut prior = Bookmark::new("Existing", 150_000_000, DemodMode::Nfm, 12_500.0);
    prior.scan_enabled = true;
    store.borrow_mut().push(prior);
    assert!(!store.save_edits());

    let rows = choices(&store);
    assert!(rows[0].borrow().already_bookmarked);
    assert!(!rows[1].borrow().already_bookmarked);
    rows[1].borrow_mut().selected = true;
    let status = gtk4::Label::new(None);
    assert!(!save_selection(&rows, &store, &status));
    assert!(status.is_visible() && status.has_css_class("error"));
    assert!(status.text().contains("Import failed"));
    assert!(rows[1].borrow().selected);
    assert_eq!(store.borrow().len(), 1);

    fs::remove_file(parent).expect("restore storage");
    assert!(save_selection(&rows, &store, &status));
    assert_eq!(store.borrow().len(), 2);
    assert!(!save_selection(&rows, &store, &status));
    let saved = BookmarkStore::open(path);
    let list = saved.borrow();
    assert_eq!(list.len(), 2);
    assert!(list[0].scan_enabled);
    assert_eq!(list[0].name, "Existing");
    assert_eq!(list[1].name, "Fire - Dispatch");
    assert_eq!(list[1].rr_import_id.as_deref(), Some("2"));
    assert_eq!(list[1].frequency, 150_012_500);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn bookmark_import_cannot_replace_a_file_that_failed_to_load() {
    libadwaita::init().expect("GTK display");
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("bookmarks.json");
    let original = b"\xff\xfe";
    fs::write(&path, original).expect("invalid UTF-8");
    let store = BookmarkStore::open(path.clone());
    let rows = choices(&store);
    rows[1].borrow_mut().selected = true;
    let status = gtk4::Label::new(None);
    assert!(!save_selection(&rows, &store, &status));
    assert!(status.text().contains("Could not load bookmarks"));
    assert!(store.borrow().is_empty());
    assert_eq!(fs::read(path).expect("untouched file"), original);
}
