use super::*;
use crate::state::AppState;
use glib::prelude::ObjectExt;
use sdr_scanner::range::RangeSettings;
use serde_json::json;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const LOW: u64 = 150_000_000;
const HIGH: u64 = 150_025_000;

fn grid() -> FrequencyGrid {
    RangeSettings::new(LOW, HIGH).grid().expect("test grid")
}

fn until(done: impl Fn() -> bool) {
    let context = glib::MainContext::ref_thread_default();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for GTK");
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn unsupported_version_cannot_supply_a_selection_or_issue_a_tune() {
    let config = Arc::new(ConfigManager::in_memory(
        &json!({"range_search":{"version":99}}),
    ));
    let (tx, rx) = mpsc::channel();
    let app = AppState::new_shared(tx, Arc::clone(&config));
    assert_eq!(app.range_search.selection(), None);
    let preview = app
        .range_search
        .preview(grid())
        .expect_err("unknown version");
    let edit = app
        .range_search
        .apply(Edit::Select(grid()), |_| unreachable!())
        .expect_err("unknown version");
    for error in [preview, edit] {
        assert!(matches!(*error, PreferencesError::Version(99)));
    }
    assert!(!app.is_running.get());
    assert!(rx.try_recv().is_err());
    config.read(|root| assert_eq!(root["range_search"]["version"], 99));
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK")]
fn restored_selection_only_delivers_validated_changes_to_the_receiver_owner() {
    adw::init().expect("display");
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("config.json");
    let load =
        || Arc::new(ConfigManager::load(&path, &json!({"scanner_cluster":true})).expect("config"));
    let (tx, rx) = mpsc::channel();
    let app = AppState::new_shared(tx.clone(), load());
    let model = &app.range_search;
    assert!(model.selection().is_none());
    let (send, receive) = mpsc::channel();
    let publish = |s| send.send(s).expect("receiver owner");
    model.apply(Edit::Select(grid()), publish).expect("select");
    assert!(receive.recv().expect("initial").lockouts.is_empty());
    model
        .apply(Edit::Lockout(grid(), LOW), publish)
        .expect("lock");
    let locked = receive.recv().expect("replan");
    assert_eq!(locked.lockouts, BTreeSet::from([LOW]));
    assert!(
        model
            .apply(Edit::Lockout(grid(), LOW + 1), publish)
            .is_err()
    );
    let other = RangeSettings::new(LOW, LOW).grid().expect("other");
    let conflict = model
        .apply(Edit::Clear(other), publish)
        .expect_err("different grid");
    assert!(matches!(*conflict, PreferencesError::Conflict));
    assert!(receive.try_recv().is_err());
    until(|| !model.unsaved());
    let restored = AppState::new_shared(tx, load());
    assert_eq!(restored.range_search.selection(), Some(locked));
    assert!(!restored.is_running.get());
    assert!(rx.try_recv().is_err());
    for edit in [
        Edit::Unlock(grid(), LOW),
        Edit::Lockout(grid(), HIGH),
        Edit::Clear(grid()),
    ] {
        restored.range_search.apply(edit, publish).expect("edit");
    }
    until(|| !restored.range_search.unsaved());
    assert!(load().range_search().expect("saved").lockouts().is_empty());
    load().read(|root| assert_eq!(root["scanner_cluster"], true));
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK")]
fn failed_flush_reports_unsaved_lockout_and_retry_persists_it() {
    adw::init().expect("display");
    let dir = tempfile::tempdir().expect("temp");
    let folder = dir.path().join("settings");
    let moved = dir.path().join("offline");
    let path = folder.join("config.json");
    let load = || ConfigManager::load(&path, &json!({})).expect("config");
    let model = RangeSearch::load(Arc::new(load()));
    let overlay = adw::ToastOverlay::new();
    model.attach(&overlay);
    model.apply(Edit::Select(grid()), |_| {}).expect("select");
    until(|| !model.unsaved());
    std::fs::rename(&folder, &moved).expect("simulate loss");
    model
        .apply(Edit::Lockout(grid(), LOW), |s| {
            assert!(s.lockouts.contains(&LOW));
        })
        .expect("live");
    until(|| model.notice.upgrade().is_some());
    assert!(model.unsaved());
    assert!(model.selection().expect("session").lockouts.contains(&LOW));
    let toast = model.notice.upgrade().expect("visible retry");
    assert!(toast.title().expect("notice").contains("Unsaved"));
    assert_eq!(toast.button_label().as_deref(), Some("Retry save"));
    std::fs::rename(&moved, &folder).expect("restore storage");
    toast.emit_by_name::<()>("button-clicked", &[]);
    until(|| !model.unsaved() && model.notice.upgrade().is_none());
    assert!(
        load()
            .range_search()
            .expect("saved")
            .lockouts()
            .contains(&LOW)
    );
}
