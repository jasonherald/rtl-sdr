use super::*;
use crate::sidebar::bookmarks_panel::build_with_store;
use crate::sidebar::navigation_panel::BookmarkChange;
use gtk4::prelude::*;
use sdr_types::DemodMode;
use std::cell::Cell;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

fn station() -> Bookmark {
    Bookmark::new("Dispatch", 150_012_500, DemodMode::Nfm, 12_500.0)
}

#[test]
fn failed_bookmark_save_keeps_the_previous_file() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    // A valid Linux file name with no room for the atomic writer's
    // longer temporary suffix. This also fails for privileged test users.
    let path = dir.path().join(format!("{}.json", "b".repeat(250)));
    let original = b"[\n]\n";
    fs::write(&path, original)?;
    assert!(save_bookmarks_at(&path, &[station()]).is_err());
    assert_eq!(fs::read(&path)?, original);
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[test]
fn bookmark_save_follows_a_symlink() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("bookmarks.json");
    let target = dir.path().join("private.json");
    fs::write(&target, "[]")?;
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
    symlink("private.json", &path)?;
    save_bookmarks_at(&path, &[station()])?;
    assert!(path.is_symlink());
    assert_eq!(fs::metadata(&target)?.permissions().mode() & 0o777, 0o600);
    assert_eq!(
        load_bookmarks_at(&target)?[0].frequency,
        station().frequency
    );
    Ok(())
}

#[test]
fn bookmark_save_reports_directory_creation_errors_and_creates_missing_parents() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let parent = dir.path().join("sdr-rs");
    let path = parent.join("bookmarks.json");
    fs::write(&parent, "blocked")?;
    assert!(save_bookmarks_at(&path, &[station()]).is_err());
    assert_eq!(fs::read_to_string(&parent)?, "blocked");
    fs::remove_file(parent)?;
    save_bookmarks_at(&path, &[station()])?;
    assert_eq!(load_bookmarks_at(&path)?[0].name, "Dispatch");
    Ok(())
}

fn button<T: IsA<gtk4::Widget>>(parent: &gtk4::Widget, tip: &str) -> Option<T> {
    if parent.tooltip_text().as_deref() == Some(tip) {
        return parent.clone().downcast().ok();
    }
    let mut child = parent.first_child();
    while let Some(widget) = child {
        if let Some(found) = button(&widget, tip) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn failed_bookmark_toggles_stay_live_and_retry_saves_the_latest_list() {
    adw::init().expect("GTK display");
    let dir = tempfile::tempdir().expect("temporary directory");
    let parent = dir.path().join("offline");
    let path = parent.join("bookmarks.json");
    let store = BookmarkStore::open(path.clone());
    fs::write(&parent, "blocked").expect("block bookmark directory");
    store.borrow_mut().push(station());
    let overlay = adw::ToastOverlay::new();
    store.connect_overlay(&overlay);
    let panel = build_with_store(&adw::EntryRow::new(), Rc::clone(&store));
    let changes = Rc::new(Cell::new(0));
    let count = Rc::clone(&changes);
    panel.connect_mutated(move |change| {
        count.set(count.get() + usize::from(change == BookmarkChange::ReprojectScanner));
    });
    let list = panel.bookmark_list.upcast_ref();
    button::<gtk4::CheckButton>(list, "Include in scanner")
        .expect("Include in scanner")
        .set_active(true);
    let warning = store.notice.upgrade().expect("unsaved changes");
    let message = warning.title().expect("message");
    assert!(message.contains("Unsaved bookmark"));
    assert_eq!(warning.button_label().as_deref(), Some("Retry save"));
    assert_eq!(warning.timeout(), 0);
    button::<gtk4::ToggleButton>(list, "Scanner priority channel")
        .expect("Scanner priority channel")
        .set_active(true);
    assert_eq!(changes.get(), 2);
    assert_eq!(store.borrow()[0].priority, 1);
    assert!(store.borrow()[0].scan_enabled);
    let latest = store.notice.upgrade().expect("retry after priority change");
    fs::remove_file(parent).expect("restore storage");
    latest.emit_by_name::<()>("button-clicked", &[]);
    assert!(store.notice.upgrade().is_none());
    let saved = load_bookmarks_at(&path).expect("saved edits");
    assert!(saved[0].scan_enabled);
    assert_eq!(saved[0].priority, 1);
    assert_eq!(changes.get(), 2);
    button::<gtk4::Button>(list, "Delete bookmark")
        .expect("Delete bookmark")
        .emit_clicked();
    assert!(store.borrow().is_empty());
    assert_eq!(fs::read_to_string(&path).expect("saved list"), "[]");
    assert_eq!(changes.get(), 3);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn unreadable_bookmark_file_is_never_overwritten() {
    adw::init().expect("GTK display");
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("bookmarks.json");
    for original in [
        b"\xff\xfe".as_slice(),
        b"[",
        br#"[{"frequency":"invalid"}]"#,
    ] {
        fs::write(&path, original).expect("unreadable file");
        let store = BookmarkStore::open(path.clone());
        let overlay = adw::ToastOverlay::new();
        store.connect_overlay(&overlay);
        let warning = store.notice.upgrade().expect("load warning");
        assert!(
            warning
                .title()
                .expect("message")
                .contains("Could not load bookmarks")
        );
        assert!(warning.button_label().is_none());
        store.borrow_mut().push(station());
        assert!(!store.save_edits());
        assert!(store.append_saved(vec![station()]).is_err());
        assert_eq!(store.borrow().len(), 1);
        assert_eq!(fs::read(&path).expect("original file"), original);

        // Fixing access cannot make a list that missed the original safe to write.
        fs::write(&path, b"[]").expect("repaired file");
        assert!(!store.save_edits());
        assert_eq!(fs::read(&path).expect("repaired file"), b"[]");
        assert!(BookmarkStore::open(path.clone()).save_edits());
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn saved_bookmark_notifies_once_with_the_effect_on_scanner_channels() {
    adw::init().expect("GTK display");
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("bookmarks.json");
    let store = BookmarkStore::open(path.clone());
    let entry = adw::EntryRow::new();
    let panel = build_with_store(&entry, store);
    let events = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&events);
    panel.connect_mutated(move |change| {
        let persisted = load_bookmarks_at(&path).map(|items| items.len()).ok();
        observed.borrow_mut().push((change, persisted));
    });
    panel
        .append_saved(&entry, station())
        .expect("save discovery");
    let mut channel = station();
    channel.name = "Priority dispatch".into();
    channel.scan_enabled = true;
    panel.append_saved(&entry, channel).expect("save channel");
    panel.rebuild(&entry);
    assert_eq!(
        events.borrow().as_slice(),
        &[
            (BookmarkChange::ListOnly, Some(1)),
            (BookmarkChange::ReprojectScanner, Some(2))
        ]
    );
}
