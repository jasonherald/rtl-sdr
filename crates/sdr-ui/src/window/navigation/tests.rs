use super::*;
use crate::sidebar::navigation_panel::BookmarkChange;
use crate::sidebar::{bookmarks_panel::build_with_store, navigation_panel::BookmarkStore};
use std::{cell::Cell, fs, sync::mpsc};

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn bookmark_add_and_save_keep_the_live_station_until_storage_recovers() {
    adw::init().expect("GTK display");
    let dir = tempfile::tempdir().expect("temporary directory");
    let parent = dir.path().join("offline");
    let path = parent.join("bookmarks.json");
    let store = BookmarkStore::open(path.clone());
    fs::write(&parent, "blocked").expect("block bookmark directory");
    let overlay = adw::ToastOverlay::new();
    store.connect_overlay(&overlay);
    let mut panels = sidebar::build_panels();
    let name = &panels.navigation.name_entry;
    panels.bookmarks = Rc::new(build_with_store(name, Rc::clone(&store)));
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let (tx, _rx) = mpsc::channel();
    let state = AppState::new_shared(tx, config.into());
    wire_add_bookmark_button(&panels, &state);
    wire_save_bookmark_button(&panels, &state);
    let changes = Rc::new(Cell::new(0));
    let count = Rc::clone(&changes);
    panels.bookmarks.connect_mutated(move |change| {
        count.set(count.get() + usize::from(change == BookmarkChange::ReprojectScanner));
    });

    state.center_frequency.set(150_000_000.0);
    name.set_text("Dispatch");
    panels.navigation.add_button.emit_clicked();
    assert_eq!(store.borrow()[0].name, "Dispatch");
    let panel = &panels.bookmarks;
    let first = panel.bookmark_list.row_at_index(0).expect("new row");
    first.emit_by_name::<()>("activated", &[]);
    let save = || panel.on_save.borrow().as_ref().expect("save handler")();
    state.center_frequency.set(150_012_500.0);
    save();
    assert_eq!(store.borrow()[0].frequency, 150_012_500);
    assert_eq!(panel.active_bookmark.borrow().frequency, 150_012_500);
    assert!(!path.exists());

    fs::remove_file(parent).expect("restore storage");
    save();
    let saved = BookmarkStore::open(path);
    assert_eq!(saved.borrow().len(), 1);
    assert_eq!(saved.borrow()[0].frequency, 150_012_500);
    assert_eq!(changes.get(), 3);
}
